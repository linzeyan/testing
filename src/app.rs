use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::gui_zoom::kb_shortcuts::{ZOOM_IN, ZOOM_IN_SECONDARY, ZOOM_OUT, ZOOM_RESET};
use eframe::egui::{self, Color32, Key, KeyboardShortcut, Modifiers, RichText};

use crate::appearance::Appearance;
use crate::codeedit::MAX_HITS;
use crate::graphql::{self, Operation};
use crate::http;
use crate::i18n::{fill, n_, t, tf};
use crate::icons::{self as icon, Icon};
use crate::logfile::redact;
use crate::model::{
    self, Auth, Body, Example, Inherited, KeyValue, METHODS, Request, Scope, SortBy, Source,
};
use crate::net::{self, Network, ProxyMode};
use crate::runner::{RunItem, RunOptions};
use crate::store::{self, Node, Workspace};
use crate::stream::{self, Event};
use crate::varedit::{self, Complete, Picked, var_edit};
use crate::workbench::actions::follow;
use crate::workbench::background::capture_view;
use crate::workbench::dialogs::{Dialog, Doomed, NameKind, TreeAction};
use crate::workbench::editor::{
    Compose, Explorer, Format, Rpcs, VarLine, composes, from_bulk, schema_snippet, source_label,
    streams, to_bulk, var_lines,
};
use crate::workbench::mcp::{MCP_CLIENTS, mcp_setup};
use crate::workbench::response::{
    LIVE_FILTER_MAX, Row, external_type, fold_end, hidden_ranges, json_path_at, media_type,
    remember, shown_view, unhide, wrap_rows,
};
use crate::workbench::runner::{RunState, run_order, tree_requests};
use crate::workbench::switcher::{ACTIONS, Action, Go, filtered, fuzzy, outermost, switch_targets};
use crate::workbench::syntax::{Kind, Lang, json_tokens};
use crate::workbench::tabs::{FolderTab, Repeat, ReqTab, RespTab, ScriptTab, SettingsTab, Update};
use crate::workbench::tasks::{CaptureView, LoadView, StreamSession};
use crate::workbench::text::{
    BytesView, UTC_OFFSET, ago, applied_text, captured_request, clock, counted, failure_line,
    flow_method, flow_text, human_size, leaf_name, mb, method_name, pretty_event, short_method,
    status_meaning, trust_steps,
};
use crate::workbench::vars::clip;

type ResponseView = crate::workbench::response::ResponseView<egui::TextureHandle>;
type Shown = crate::workbench::response::Shown<egui::TextureHandle>;
type Undo = (egui::Id, egui::text_edit::TextEditState);
type Open = crate::workbench::open::Open<Undo>;
type Tab = crate::workbench::open::Tab<egui::TextureHandle, Undo>;
type Workbench = crate::workbench::Workbench<egui::TextureHandle, Undo>;

fn repaint(ctx: &egui::Context) -> crate::workbench::Repaint {
    let ctx = ctx.clone();
    crate::workbench::Repaint::new(move |wait| match wait {
        None => ctx.request_repaint(),
        Some(wait) => ctx.request_repaint_after(wait),
    })
}

const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
/// Below this workbench width (logical px) the response goes under the request: each half
/// needs ~500 for the URL bar's buttons and the status line not to be cut off.
const NARROW: f32 = 1000.0;

/// What a pane keeps of a window too small for the sizes its neighbours were given or
/// dragged to in a bigger one: a panel gets no more than leaves this beside it. Squeezed
/// under it, the request and its response were cut off or gone, and their rows, with no
/// width to lie in, wrapped into a column that grew the request over the response. This
/// is what the smallest window (720 wide) leaves beside the sidebar as it comes: the
/// request's rows are laid out to fit that, and its settings grids, of fixed columns,
/// fit no less.
const MAIN_LEAST: f32 = 460.0;
/// And what a panel beside the request (the code, the variables) is never under.
const SIDE_LEAST: f32 = 240.0;
/// The same for the response under the request: its status line and a few lines of body.
const RESPONSE_LEAST: f32 = 160.0;
/// And for a stream one writes to: its message box, and a few lines of its log or of the
/// message opened from it.
const STREAM_LEAST: f32 = 240.0;
/// An opened item under its list (`under_list`): a row of buttons and four lines of it,
/// and three rows of the list.
const DETAIL_LEAST: f32 = 90.0;
const LIST_LEAST: f32 = 60.0;
/// What a dialog keeps clear of the window's edge, on each side.
const DIALOG_MARGIN: f32 = 24.0;
/// A text field's own margins, left and right together: its `desired_width` is the
/// text's, without them.
const FIELD_MARGINS: f32 = 8.0;
const SEND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
const FIND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
const CLOSE_TAB: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
const REOPEN_TAB: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::T);
const DUPLICATE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
const NEW_REQUEST: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
const FOCUS_URL: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
const SWITCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::K);
const SETTINGS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);
const SHIFT_COMMAND: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
const SAVE_AS: KeyboardShortcut = KeyboardShortcut::new(SHIFT_COMMAND, Key::S);
const SEND_DOWNLOAD: KeyboardShortcut = KeyboardShortcut::new(SHIFT_COMMAND, Key::Enter);
const RENAME: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F2);
const CODE: KeyboardShortcut = KeyboardShortcut::new(SHIFT_COMMAND, Key::G);
const EDIT_ENV: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::E);
// Ctrl on a Mac too, as in its browsers: ⌘Tab belongs to the system.
const NEXT_TAB: KeyboardShortcut = KeyboardShortcut::new(Modifiers::CTRL, Key::Tab);
const PREV_TAB: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::CTRL.plus(Modifiers::SHIFT), Key::Tab);
/// What Ctrl+K also offers, by key.
const KEYED_ACTIONS: [(KeyboardShortcut, Action); 6] = [
    (
        KeyboardShortcut::new(SHIFT_COMMAND, Key::N),
        Action::NewFolder,
    ),
    (
        KeyboardShortcut::new(Modifiers::COMMAND, Key::O),
        Action::ImportAny,
    ),
    (
        KeyboardShortcut::new(Modifiers::COMMAND, Key::Backslash),
        Action::Sidebar,
    ),
    (
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::ALT), Key::V),
        Action::SideBySide,
    ),
    (
        KeyboardShortcut::new(Modifiers::COMMAND, Key::Slash),
        Action::Shortcuts,
    ),
    // VS Code's key for its bottom panel.
    (
        KeyboardShortcut::new(Modifiers::COMMAND, Key::J),
        Action::Response,
    ),
];
#[cfg(test)]
const FILTER_HINT: &str = "Filter by name";
/// Lines longer than this are clipped in the viewer; JSON is pretty-printed first so
/// only non-JSON minified bodies hit it.
const MAX_LINE: usize = 4096;
// Status colours are shared by both themes: each keeps 3:1 contrast on the dark and the
// light background alike.
const RED: Color32 = Color32::from_rgb(220, 80, 80);
const ORANGE: Color32 = {
    let [r, g, b] = crate::workbench::palette::ORANGE;
    Color32::from_rgb(r, g, b)
};
/// A dot in this says something is set inside (a body, auth, scripts); ORANGE's says
/// unsaved edits. The Send button's blue.
/// macOS's system blue (light), deep enough for white text on the dark theme too.
const BLUE: Color32 = Color32::from_rgb(0, 122, 255);
/// The raw body's languages and the Content-Type each sets; Text sends the default.
const RAW_TYPES: [(&str, &str); 4] = [
    ("Text", ""),
    ("XML", "application/xml"),
    ("HTML", "text/html"),
    ("JavaScript", "application/javascript"),
];
const ENV_COLORS: [(&str, Color32); 5] = [
    (n_("Red"), RED),
    (n_("Orange"), ORANGE),
    (n_("Green"), Color32::from_rgb(80, 180, 100)),
    (n_("Blue"), Color32::from_rgb(70, 130, 220)),
    (n_("Purple"), Color32::from_rgb(160, 100, 220)),
];

type Then = Box<dyn FnOnce(&mut App, &egui::Context)>;

pub struct App {
    pub wb: Workbench,
    /// Set each frame: the workbench is too narrow for side by side.
    narrow: bool,
    /// Set each frame: the window is too narrow for the sidebar, the request and a panel
    /// beside it (the code, the variables) abreast. The sidebar is out of the way until
    /// the panel is closed or the window wider, whatever its toggle says, as the response
    /// goes under the request in a narrow one.
    crowded: bool,
    /// macOS: the window's content runs under a transparent title bar, so the top row
    /// keeps clear of the traffic lights and moves the window when dragged.
    pub in_title_bar: bool,
    /// Measured each frame: the widest row of the sidebar's buttons, which its separator
    /// can't be dragged past.
    sidebar_min: f32,
    /// What `appearance` was when last applied; differs on the first frame and after a
    /// change in Settings.
    applied: Option<Appearance>,
    /// The theme the native title bar was last given (dark?), and the system's then: the
    /// system changing it re-darkens it (Windows, `appearance::title_bar`).
    title_bar: Option<(bool, Option<egui::Theme>)>,
    /// Whether the window was checked against the screen yet, which happens once.
    fitted: bool,
    /// The window as last saved neither maximized nor full screen (see `save`).
    window: Option<WindowSettings>,
    /// The system's fonts for the pickers, read when Settings first opens.
    font_families: Option<Vec<(String, bool)>>,
    /// Focus to move to on the next frame, once the target widget exists.
    focus_request: Option<egui::Id>,
    /// The request the editor showed last frame.
    editing: Option<PathBuf>,
    /// The text fields focused while it showed: their undo history goes with it.
    edited: Vec<egui::Id>,
    /// Frames over 50 ms not logged yet: how many, the worst (s), when last logged.
    slow_frames: (u32, f32, Option<Instant>),
    renderer: String,
    /// What the window shows: a frame that comes to the same picture isn't drawn again.
    pub painted: crate::paint::Painted,
}

impl App {
    fn export_dialog(&mut self, dir: &Path, format: Format) {
        let name = match dir == self.wb.ws.collections() {
            true => "API".to_owned(),
            false => {
                crate::store::unescape_name(&dir.file_name().unwrap_or_default().to_string_lossy())
            }
        };
        let (file, filter) = format.file(&name);
        if let Some(to) = pick_file(&file, &[filter], true) {
            self.wb.export(dir, format, Path::new(&to));
        }
    }

    pub fn new(ws: Workspace, renderer: String) -> Self {
        Self {
            wb: Workbench::new(ws),
            narrow: false,
            crowded: false,
            in_title_bar: false,
            sidebar_min: 0.0,
            applied: None,
            title_bar: None,
            fitted: false,
            window: None,
            font_families: None,
            focus_request: None,
            editing: None,
            edited: Vec::new(),
            slow_frames: (0, 0.0, None),
            renderer,
            painted: Default::default(),
        }
    }

    /// The keys added after the first ones (#15), taken before Ctrl+S, Ctrl+Enter and
    /// Ctrl+N in `ui`: a shortcut also matches with Shift held, so the longer go first.
    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        use crate::appearance::{DEFAULT_SIZE, SIZES};
        let pressed = |key: &KeyboardShortcut| ui.input_mut(|i| i.consume_shortcut(key));
        let free = self.wb.dialog.is_none() && self.wb.env_editor.is_none();
        for (key, action) in KEYED_ACTIONS {
            if pressed(&key) && free {
                self.act(action);
            }
        }
        // The request's own keys do nothing while a folder page hides it.
        let request = !self.wb.folder_shown;
        if pressed(&SAVE_AS) && free && request {
            self.wb.ask_save_as();
        }
        if pressed(&SEND_DOWNLOAD)
            && free
            && request
            && let Some(open) = &self.wb.open
            && !streams(&open.draft, &self.wb.grpc_methods)
            && open.draft.method != "GRPC"
            && !self.wb.pending.iter().any(|p| p.path == open.path)
        {
            self.wb.ask_download();
        }
        if pressed(&RENAME)
            && free
            && let Some(path) = self.tree_target()
        {
            self.wb.dialog = Some(Dialog::name(
                NameKind::Rename(path.clone()),
                self.wb.name_of(&path),
            ));
        }
        if pressed(&CODE) && self.wb.open.is_some() {
            self.wb.code = !self.wb.code;
        }
        if pressed(&EDIT_ENV) && free {
            // The active environment's variables, or the globals when none is.
            self.open_env_editor(self.wb.active_env.clone(), &[]);
        }
        // Zoom steps the text size (Settings > General) a point a press, so there is one
        // scale, kept with the rest of the appearance. egui's own keyboard zoom (off in
        // `appearance::apply`) scaled the whole UI but was never kept, and eframe saves the
        // window's size divided by it, so a zoomed window came back resized at the next start.
        // ⌘= too: "+" unshifted on US keyboards.
        let size = self.wb.appearance.size;
        for (key, step) in [(ZOOM_IN, 1.0), (ZOOM_IN_SECONDARY, 1.0), (ZOOM_OUT, -1.0)] {
            if pressed(&key) && free {
                self.wb.appearance.size = (size + step).clamp(*SIZES.start(), *SIZES.end());
            }
        }
        if pressed(&ZOOM_RESET) && free {
            self.wb.appearance.size = DEFAULT_SIZE;
        }
        if self.wb.appearance.size != size {
            self.wb.save_state();
        }
        // Ctrl+1…8 go to that tab, Ctrl+9 to the last, as in browsers.
        let keys = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
        ];
        let keys = keys.into_iter().chain([Key::Num7, Key::Num8, Key::Num9]);
        let numbered = (keys.enumerate())
            .find(|(_, key)| pressed(&KeyboardShortcut::new(Modifiers::COMMAND, *key)));
        let (prev, next) = (pressed(&PREV_TAB), pressed(&NEXT_TAB));
        if !free || self.wb.tabs.is_empty() {
            return;
        }
        let (last, len) = (self.wb.tabs.len() - 1, self.wb.tabs.len());
        // The chips come first: from one, next is the first tab and ⌘1 the first too.
        let runner = self.wb.runner.is_some() && self.wb.runner_shown;
        let page = runner || self.wb.capture_shown || self.wb.folder_shown;
        let at = (self.wb.open.as_ref())
            .and_then(|o| self.wb.tab_index(&o.path))
            .filter(|_| !page);
        let to = match (numbered, at) {
            (Some((8, _)), _) => Some(last),
            (Some((n, _)), _) => Some(n.min(last)),
            (None, Some(at)) if next => Some((at + 1) % len),
            (None, Some(at)) if prev => Some((at + len - 1) % len),
            (None, None) if next => Some(0),
            (None, None) if prev => Some(last),
            _ => None,
        };
        if let Some(to) = to.filter(|&to| Some(to) != at) {
            self.wb.activate(self.wb.tabs[to].path.clone(), false);
        }
    }

    fn env_color(&self) -> Option<Color32> {
        let rgb = self
            .wb
            .active_env
            .as_ref()
            .and_then(|e| self.wb.env_colors.get(e))?;
        Some(Color32::from_rgb(rgb[0], rgb[1], rgb[2]))
    }

    fn open_env_editor(&mut self, env: Option<String>, add: &[String]) {
        if let Some(cell) = self.wb.open_env_editor(env, add) {
            self.focus_request = Some(egui::Id::new(("env-shared", cell.0, cell.1)));
        }
    }

    /// The fonts and style chosen in Settings, when they changed. Called before the first
    /// frame too, which egui would otherwise draw in its own and then redraw in these.
    /// The Mac's menu bar: File, Request and View, each item one of the shortcuts, so the
    /// menu and the keys can't come to do different things.
    #[cfg(target_os = "macos")]
    pub fn install_menu(&self, ctx: &egui::Context) {
        use crate::menu::Row::{Keys, Separator};
        // Before the first frame, which is what sets it otherwise.
        crate::i18n::set(self.wb.appearance.language);
        let file = vec![
            Keys(t("New request"), NEW_REQUEST),
            Keys(t("New collection"), KEYED_ACTIONS[0].0),
            Keys(t("Import…"), KEYED_ACTIONS[1].0),
            Separator,
            Keys(t("Save"), SAVE),
            Keys(t("Save as…"), SAVE_AS),
            Keys(t("Duplicate"), DUPLICATE),
            Separator,
            Keys(t("Close tab"), CLOSE_TAB),
            Keys(t("Reopen closed tab"), REOPEN_TAB),
        ];
        let request = vec![
            Keys(t("Send"), SEND),
            Keys(t("Send and download…"), SEND_DOWNLOAD),
            Separator,
            Keys(t("Select the URL"), FOCUS_URL),
            Keys(t("Code"), CODE),
            Keys(t("Edit environment"), EDIT_ENV),
        ];
        let view = vec![
            Keys(t("Go to a request, folder or action"), SWITCH),
            Keys(t("Find in the response"), FIND),
            Separator,
            Keys(t("Show or hide the sidebar"), KEYED_ACTIONS[2].0),
            Keys(t("Side by side or stacked"), KEYED_ACTIONS[3].0),
            Separator,
            Keys(t("Keyboard shortcuts"), KEYED_ACTIONS[4].0),
        ];
        let menus = vec![
            (t("File"), file),
            (t("Request"), request),
            (t("View"), view),
        ];
        crate::menu::install(ctx, menus);
    }

    pub fn apply_appearance(&mut self, ctx: &egui::Context) {
        if self.applied.as_ref() != Some(&self.wb.appearance) {
            if let Err(e) = crate::appearance::apply(ctx, &self.wb.appearance) {
                self.wb.fail(e);
            }
            self.applied = Some(self.wb.appearance.clone());
        }
    }

    /// For the real app: the window as saved last time, which `save` keeps un-maximized.
    pub fn restore_window(&mut self, storage: Option<&dyn eframe::Storage>) {
        self.window = storage.and_then(|s| eframe::get_value(s, WINDOW_KEY));
    }

    /// `download`: stream a successful body to this file instead of keeping it.
    /// `cpu`: what the last frame took (eframe's measure: the UI, tessellation and drawing,
    /// which WARP does on the CPU). Slow ones are what the VDI's CPU spikes were made of.
    fn log_frame(&mut self, cpu: Option<f32>) {
        if self.wb.status != self.wb.logged_status {
            if !self.wb.status.is_empty() {
                log::info!("status: {}", redact(&self.wb.status));
            }
            self.wb.logged_status.clone_from(&self.wb.status);
        }
        let (count, worst, logged) = &mut self.slow_frames;
        if let Some(cpu) = cpu.filter(|s| *s > 0.05) {
            (*count, *worst) = (*count + 1, worst.max(cpu));
        }
        // At most a line a second.
        if *count > 0 && logged.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            let ms = *worst * 1000.0;
            log::info!("{count} frames over 50 ms, the slowest {ms:.0} ms");
            (*count, *worst, *logged) = (0, 0.0, Some(Instant::now()));
        }
    }

    fn follow_move(&mut self, old: &Path, new: &Path) {
        self.wb.follow_move(old, new);
        // The same request still: it keeps its undo history.
        self.editing.iter_mut().for_each(|p| follow(p, old, new));
    }

    /// After a drag and drop in the tree, with where each went; a reorder in place keeps
    /// the path.
    fn moved(&mut self, moves: Vec<(PathBuf, Result<PathBuf, String>)>) {
        let (mut last, mut count, mut errors) = (None, 0, Vec::new());
        for (path, result) in moves {
            match result {
                Ok(new) => {
                    if new != path {
                        self.follow_move(&path, &new);
                        count += 1;
                    }
                    last = Some(new);
                }
                Err(e) => errors.push(e),
            }
        }
        self.wb.tree_picked.clear();
        if let Some(new) = last {
            if count == 1 {
                self.wb.status = tf("Moved to \"{}\"", &[&self.wb.ws.display_name(&new)]);
            } else if count > 1 {
                let dir = new
                    .parent()
                    .map(|d| self.wb.ws.display_name(d))
                    .unwrap_or_default();
                self.wb.status = tf("Moved {} items to \"{}\"", &[&count, &dir]);
            }
            self.wb.reload();
            self.wb.save_state();
            self.wb.reveal = Some(new);
        }
        if !errors.is_empty() {
            self.wb.fail(errors.join("; "));
        }
    }

    fn submit_name(&mut self) {
        let named = self.wb.submit_name();
        if let Some((old, new)) = named.moved {
            self.editing.iter_mut().for_each(|p| follow(p, &old, &new));
        }
        if let Some(cell) = named.env_cell {
            self.focus_request = Some(egui::Id::new(("env-shared", cell.0, cell.1)));
        }
    }
}

impl App {}

/// A "…" button that fills `path` from the system's file dialog; `save` asks where to
/// write instead. A file inside the workspace comes back relative to it, so the path still
/// works in a clone on another machine.
/// Focuses the text field `id` with all of `text` selected, so typing replaces it.
fn focus_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    let end = egui::text::CCursor::new(text.chars().count());
    let all = egui::text_selection::CCursorRange::two(egui::text::CCursor::new(0), end);
    state.cursor.set_char_range(Some(all));
    state.store(ctx, id);
    // Focused now, not via `focus_request`: an unfocused TextEdit collapses the selection
    // when it draws.
    ctx.memory_mut(|m| m.request_focus(id));
}

fn browse(ui: &mut egui::Ui, path: &mut String, filters: &[(&str, &[&str])], save: bool) -> bool {
    let hint = if save {
        t("Choose where to save")
    } else {
        t("Choose a file")
    };
    if !icon_button(ui, icon::FOLDER_OPEN, hint, None)
        .on_hover_text(hint)
        .clicked()
    {
        return false;
    }
    let chosen = pick_file(path, filters, save);
    if let Some(p) = &chosen {
        *path = p.clone();
    }
    chosen.is_some()
}

fn pick_file(current: &str, filters: &[(&str, &[&str])], save: bool) -> Option<String> {
    let mut dialog = rfd::FileDialog::new();
    for (name, exts) in filters {
        dialog = dialog.add_filter(*name, exts);
    }
    let current = Path::new(current.trim());
    let cwd = std::env::current_dir().unwrap_or_default();
    let dir = current.parent().map(|d| cwd.join(d)).filter(|d| d.is_dir());
    dialog = dialog.set_directory(dir.unwrap_or_else(|| cwd.clone()));
    if let Some(name) = current.file_name() {
        dialog = dialog.set_file_name(name.to_string_lossy());
    }
    let chosen = match save {
        true => dialog.save_file(),
        false => dialog.pick_file(),
    }?;
    let shown = chosen.strip_prefix(&cwd).unwrap_or(&chosen);
    Some(shown.display().to_string())
}

fn filter_bar(ui: &mut egui::Ui, view: &mut ResponseView, recent: &mut Vec<String>) {
    ui.horizontal(|ui| {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut view.filter)
                // Not an auto id: the × appearing would change it and drop focus.
                .id(egui::Id::new("json-filter"))
                .hint_text(match view.json {
                    true => t("Filter: $.items[*].id"),
                    false => t("Filter: //item/@id"),
                })
                .font(egui::TextStyle::Monospace)
                .desired_width(280.0),
        );
        let edit = edit.on_hover_text(match view.json {
            true => "JSONPath: $, .key, ['key'], [0], [-1], [*], .*, ..key, [?(@.price < 10 && @.tag == 'x')]",
            false => t("XPath: /a/b, //b, *, ., .., @attr, text(), [2], [last()], [@id], [@id='x'], [name='x'], [text()='x']; prefixes are ignored"),
        });
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let live = view.raw_size <= LIVE_FILTER_MAX;
        if view.filter != view.applied && (live || enter) {
            view.apply_filter();
        }
        // Once typing is done: applied live, every prefix of a path would be kept too.
        let path = view.applied.trim();
        if edit.lost_focus() && !path.is_empty() && view.filter_error.is_empty() {
            remember(recent, path);
        }
        if !recent.is_empty() {
            let button = icon_button(ui, icon::HISTORY, t("Recent"), None)
                .on_hover_text(t("Filters used before"));
            egui::Popup::menu(&button).show(|ui| {
                for r in recent.iter() {
                    if ui.button(RichText::new(r).monospace()).clicked() {
                        view.filter = r.clone();
                        view.apply_filter();
                    }
                }
            });
        }
        if !view.filter.is_empty()
            && icon_button(ui, icon::X, t("Show the whole body"), None)
                .on_hover_text(t("Show the whole body"))
                .clicked()
        {
            view.filter.clear();
            view.apply_filter();
        }
        if !view.filter_error.is_empty() {
            ui.colored_label(ORANGE, view.filter_error.as_str());
        } else if view.filter != view.applied {
            ui.weak(t("Enter to apply"));
        }
    });
}

/// An empty stretch of the Mac's merged title bar: dragging it moves the window and a
/// double click zooms it, as a title bar's does.
fn title_bar_drag(ui: &mut egui::Ui, rect: egui::Rect) {
    let bar = ui.interact(
        rect,
        ui.id().with("title-bar"),
        egui::Sense::click_and_drag(),
    );
    if bar.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    } else if bar.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

/// The window's size on first start, and to un-maximize to when it was never seen otherwise.
pub const WINDOW_SIZE: [f32; 2] = [1200.0, 800.0];

/// eframe's key for the window in `.window.ron`.
const WINDOW_KEY: &str = "window";

/// The window as eframe saves it: egui-winit's `WindowSettings`, whose fields are private
/// (`window_settings_match_egui_winit` keeps the two alike).
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default, PartialEq, Debug)]
#[serde(default)]
struct WindowSettings {
    inner_position_pixels: Option<egui::Pos2>,
    outer_position_pixels: Option<egui::Pos2>,
    fullscreen: bool,
    maximized: bool,
    inner_size_points: Option<egui::Vec2>,
}

impl eframe::App for App {
    /// The Mac's menu bar hands its picks to the frame as key presses.
    #[cfg(target_os = "macos")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        crate::menu::take(ctx, input);
    }

    /// Only the window is kept (persistence): the app keeps its own state in the workspace.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    /// eframe has just put the window as it is into `storage`. Maximized, it came back at
    /// the maximized size, so un-maximizing it then left it filling the screen (seen on
    /// macOS): the size and place from before are saved instead, for the system to return to.
    /// Learned from these saves, not from frames: macOS zooms in steps, each not maximized.
    // ponytail: eframe saves every 30 s, so a resize in the 30 s before maximizing is missed
    // (seen on the VM); tracking frames instead needs to tell a zoom's steps from a resize.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let Some(now) = eframe::get_value::<WindowSettings>(storage, WINDOW_KEY) else {
            return;
        };
        if !now.maximized && !now.fullscreen {
            self.window = Some(now);
            return;
        }
        // Maximized since it started (the first save is 30 s in): placed by the system.
        let normal = self.window.unwrap_or(WindowSettings {
            inner_size_points: Some(WINDOW_SIZE.into()),
            ..Default::default()
        });
        let kept = WindowSettings {
            maximized: now.maximized,
            fullscreen: now.fullscreen,
            ..normal
        };
        eframe::set_value(storage, WINDOW_KEY, &kept);
    }

    /// The system's proxy can't be left pointing at a capture that's gone.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.wb.restore_system_proxy();
        let (frames, drawn) = crate::paint::counts();
        log::info!("frames: {frames} run, {drawn} drawn");
    }

    /// The window is left as it is when the frame came to the picture it shows already
    /// (`paint::Painted`). Held back here rather than by a repaint asked for later: within
    /// a frame's time egui counts that as now, and frames would run back to back until it
    /// came.
    fn wants_paint(
        &mut self,
        ctx: &egui::Context,
        primitives: &[egui::ClippedPrimitive],
        must: bool,
        kept: bool,
    ) -> eframe::Paint {
        let target = ctx.input(crate::paint::Target::of);
        self.painted.clear = ctx.global_style().visuals.panel_fill;
        let now = Instant::now();
        let (paint, wait) = (self.painted).judge(primitives, target, must, kept, now);
        std::thread::sleep(wait);
        paint
    }

    /// Opaque, where eframe's is a translucent grey: a frame drawn in part clears its rect
    /// with a rectangle (`paint::only`), which blends into what's there unless opaque. No
    /// window here is transparent, and the panels cover all of it, so it never shows.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        crate::i18n::set(self.wb.appearance.language);
        // Less what the frame waited in `wants_paint`: that is not work.
        let waited = self.painted.waited().as_secs_f32();
        self.log_frame(frame.info().cpu_usage.map(|took| took - waited));
        self.apply_appearance(ui.ctx());
        let dark = ui.ctx().theme() == egui::Theme::Dark;
        let title_bar = Some((dark, ui.input(|i| i.raw.system_theme)));
        if self.title_bar != title_bar {
            crate::appearance::title_bar(frame, dark);
            self.title_bar = title_bar;
        }
        // Restored maximized, the window was made without its saved size (main.rs): it would
        // un-maximize to winit's default. Placed once it's shown, as placing a hidden window
        // shows it unpainted.
        let placed = egui::Id::new("restored-rect");
        if let Some(w) = self.window.filter(|w| w.maximized)
            && let Some(size) = w.inner_size_points
            && !ui.data(|d| d.get_temp::<bool>(placed).unwrap_or(false))
        {
            let scale = ui.ctx().pixels_per_point();
            // As eframe clamps a saved size: never wider or taller than the monitor.
            let size = ui
                .input(|i| i.viewport().monitor_size)
                .map_or(size, |m| size.min(m));
            if crate::appearance::set_restored_rect(frame, w.outer_position_pixels, size, scale) {
                ui.data_mut(|d| d.insert_temp(placed, true));
            }
        }
        // The default size suits a desktop monitor, but at 150–175% on a laptop it ran under
        // the taskbar, hiding the status bar. Only on the first start: a window saved
        // un-maximized is the size the user left it. Maximizing comes after the window is
        // shown, and Windows zooms its first frame up to the full screen on the way: done
        // on every start, that was a blurred, enlarged tree flashing each time (VM, 175%).
        if !self.fitted
            && let Some((outer, screen)) =
                ui.input(|i| Some((i.viewport().outer_rect?, i.viewport().monitor_size?)))
        {
            self.fitted = true;
            // ponytail: the work area isn't known, so a fixed allowance stands in for a taskbar
            // or dock plus where the system puts a new window (Windows cascades it ~120 points
            // down).
            let fits = outer.width() <= screen.x && outer.height() + 160.0 <= screen.y;
            let maximized = ui.input(|i| i.viewport().maximized);
            let (saved, scale) = (self.window, ui.ctx().pixels_per_point());
            log::info!(
                "window: saved {saved:?}, outer {outer:?}, screen {screen:?}, scale {scale}, \
                 maximized {maximized:?}, fits {fits}"
            );
            if saved.is_none() && !fits && maximized != Some(true) {
                (ui.ctx()).send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        // A start-up flash is gone before anyone can describe it: the window's first sizes
        // say whether it was drawn at one size and shown at another.
        if ui.ctx().cumulative_pass_nr() < 30 {
            let id = egui::Id::new("startup-size");
            let now = ui.input(|i| (i.viewport().inner_rect, i.viewport().maximized));
            if ui.data(|d| d.get_temp(id)) != Some(now) {
                let pass = ui.ctx().cumulative_pass_nr();
                log::info!(
                    "window at pass {pass}: inner {:?}, maximized {:?}",
                    now.0,
                    now.1
                );
                ui.data_mut(|d| d.insert_temp(id, now));
            }
        }
        self.wb.receive(&repaint(ui.ctx()));
        self.wb.serve_mcp(&repaint(ui.ctx()));
        self.wb.tick_repeat(&repaint(ui.ctx()));
        // A token forgotten on an Auth tab leaves the workspace too.
        self.wb.save_tokens();
        if self.wb.auto_update
            && !matches!(self.wb.update, Update::Checking | Update::Installing(_))
            && (self.wb.updates).due(store::unix_now(), !matches!(self.wb.update, Update::Idle))
        {
            self.wb.check_updates(&repaint(ui.ctx()));
        }
        self.wb.auto_sync(&repaint(ui.ctx()));
        let focus = ui.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::WindowFocused(focused) => Some(*focused),
                _ => None,
            })
        });
        if let Some(regained) = focus {
            self.wb.sync();
            if regained {
                self.wb.refresh_from_disk();
            }
        }
        // A code editor's keys first: ⌘/ comments there, ⌘F finds there.
        crate::codeedit::take_keys(ui.ctx());
        // Consume shortcuts before widgets see them, so Ctrl+Enter doesn't also insert a newline.
        self.shortcuts(ui);
        if ui.input_mut(|i| i.consume_shortcut(&SAVE)) {
            // Save what the user is looking at, not the request hidden behind the editor.
            if self.wb.env_editor.is_some() {
                self.wb.save_env_editor();
            } else if self.wb.folder_shown && self.wb.folder_editor().is_some() {
                self.wb.save_folder_editor();
            } else {
                self.wb.save();
            }
        }
        if ui.input_mut(|i| i.consume_shortcut(&FIND)) {
            self.wb.resp_tab = RespTab::Body;
            if let Some(Shown {
                result: Ok(view), ..
            }) = &mut self.wb.response
                && view.held.is_none()
            {
                (view.find.open, view.find.focus) = (true, true);
            }
        }
        if ui.input_mut(|i| i.consume_shortcut(&SEND)) && !self.wb.folder_shown {
            let vars = self.wb.all_vars();
            let draft = self.wb.open.as_ref().map(|o| &o.draft);
            match self.wb.stream.as_mut().filter(|s| s.live) {
                Some(s) => {
                    let sent = s.send_compose(&self.wb.compose, draft, &vars);
                    self.wb.compose.error = sent.err().unwrap_or_default();
                }
                None => self.wb.send(&repaint(ui.ctx()), None),
            }
        }
        if ui.input_mut(|i| i.consume_shortcut(&CLOSE_TAB))
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
        {
            // The tab in front, which may be a folder page's.
            if self.wb.folder_shown && self.wb.folder_editor().is_some() {
                self.wb.close_folder_page(self.wb.folder_at);
            } else if let Some(path) = self.wb.open.as_ref().map(|o| o.path.clone()) {
                self.wb.close_tab(&path);
            }
        }
        if ui.input_mut(|i| i.consume_shortcut(&REOPEN_TAB))
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
        {
            self.wb.reopen_tab();
        }
        if ui.input_mut(|i| i.consume_shortcut(&DUPLICATE))
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
            && !self.wb.folder_shown
            && let Some(path) = self.wb.open.as_ref().map(|o| o.path.clone())
        {
            self.wb.duplicate(&path);
        }
        if ui.input_mut(|i| i.consume_shortcut(&NEW_REQUEST))
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
        {
            self.wb.new_request();
        }
        if ui.input_mut(|i| i.consume_shortcut(&SWITCH))
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
        {
            self.wb.dialog = Some(Dialog::Switch {
                query: String::new(),
                selected: 0,
            });
        }
        if ui.input_mut(|i| i.consume_shortcut(&SETTINGS)) {
            self.wb.settings = true;
        }
        // As the picked rows' "Delete N items", else the menu's Delete for the row the tree
        // is at; ⌘⌫ for Mac keyboards, which have no Delete. Not while typing: there the
        // keys edit the text. Picked rows aside, only after a click in the tree: a stray
        // Delete elsewhere shouldn't offer to delete the open request.
        let doomed = match self.wb.tree_picked.is_empty() {
            true => self
                .tree_target()
                .filter(|_| self.tree_focused())
                .map(|p| vec![p]),
            false => Some(self.wb.tree_picked.clone()),
        };
        if let Some(doomed) = doomed
            && self.wb.dialog.is_none()
            && self.wb.env_editor.is_none()
            && !ui.ctx().text_edit_focused()
            && ui.input_mut(|i| {
                i.consume_key(Modifiers::NONE, Key::Delete)
                    || i.consume_key(Modifiers::COMMAND, Key::Backspace)
            })
        {
            self.wb.dialog = Some(Dialog::Delete(doomed));
        }
        if ui.input_mut(|i| i.consume_shortcut(&FOCUS_URL))
            && !self.wb.folder_shown
            && let Some(open) = &self.wb.open
        {
            // Selected, as in a browser's address bar, so typing replaces it.
            focus_all(ui.ctx(), egui::Id::new("url"), &open.draft.url);
        }
        // Unsaved edits are written for the next start a while after the user did
        // something, not only on quitting: a kill or a VDI logoff loses at most that while.
        // Not on a timer of its own: an idle window draws no frames, which WARP pays for.
        if self.wb.drafts_due.is_none() && ui.input(|i| !i.events.is_empty()) {
            self.wb.drafts_due = Some(Instant::now() + KEEP_DRAFTS);
        }
        if let Some(due) = self.wb.drafts_due {
            match due.saturating_duration_since(Instant::now()) {
                // Nearly due is due: a repaint asked for within the next frame's time is
                // drawn at once, again and again until the moment comes.
                left if left < DRAFTS_SLACK => {
                    self.wb.drafts_due = None;
                    self.wb.keep_drafts();
                }
                left => ui.ctx().request_repaint_after(left),
            }
        }
        if ui.input(|i| i.viewport().close_requested()) {
            // A request's unsaved edits are kept for the next start; a folder page's aren't,
            // so quitting asks about them as closing the page does, and again quits.
            let unsaved = (self.wb.folders.iter())
                .position(|ed| ed.folder != ed.saved && !ed.confirm_discard);
            if let Some(i) = unsaved {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                (self.wb.runner_shown, self.wb.capture_shown) = (false, false);
                self.wb.close_folder_page(i);
            } else {
                self.wb.keep_drafts();
                self.wb.sync();
            }
        }

        // egui keeps a text field's undo history under its id, and the editor's fields have
        // the same ids whichever request is open: Ctrl+Z after a switch brought back the
        // last request's URL. So each request keeps its own: the fields focused while it
        // showed go with its tab, and come back with it.
        if self.wb.open.as_ref().map(|o| &o.path) != self.editing.as_ref() {
            use egui::text_edit::TextEditState;
            let ctx = ui.ctx().clone();
            let left = (self.wb.tabs.iter_mut())
                .find(|t| Some(&t.path) == self.editing.as_ref())
                .and_then(|t| t.parked.as_mut());
            if let Some(p) = left {
                let kept = |&id: &egui::Id| Some((id, TextEditState::load(&ctx, id)?));
                p.open.undo = self.edited.iter().filter_map(kept).collect();
            }
            ui.data_mut(|d| d.remove_by_type::<TextEditState>());
            let back =
                (self.wb.open.as_mut()).map_or_else(Vec::new, |o| std::mem::take(&mut o.undo));
            self.edited = back.iter().map(|(id, _)| *id).collect();
            for (id, state) in back {
                state.store(&ctx, id);
            }
            self.editing = self.wb.open.as_ref().map(|o| o.path.clone());
        }
        // The active environment's colour across the top: hard to miss when it's prod.
        if let Some(color) = self.env_color() {
            egui::Panel::top("env-color")
                .exact_size(3.0)
                .frame(egui::Frame::NONE.fill(color))
                .show(ui, |_| {});
        }
        // Where the fields' right-click menus can store a selection. None under the
        // environment editor: its Save writes back what it loaded, over a value set meanwhile.
        let scopes = match self.wb.env_editor {
            Some(_) => Vec::new(),
            None => {
                let names = |vars: &HashMap<String, String>| {
                    let mut names: Vec<String> = vars.keys().cloned().collect();
                    names.sort_by_key(|n| n.to_lowercase());
                    names
                };
                let env = (self.wb.active_env.clone()).map(|e| (Some(e), names(&self.wb.vars)));
                env.into_iter()
                    .chain([(None, names(&self.wb.globals))])
                    .collect()
            }
        };
        varedit::offer(ui.ctx(), scopes);
        if let Some(e) = crate::codeedit::status(ui.ctx()) {
            self.wb.fail(e);
        }
        // Before the status bar, whose toggle shows it. The sidebar's width is the one it
        // had: it keeps it while out of the way.
        let sidebar = egui::containers::panel::PanelState::load(ui.ctx(), "sidebar".into())
            .map_or(260.0, |state| state.size().x);
        // As it is now: asked for from the sidebar, it comes with the next frame, which
        // knows to make room for it.
        let quick_look = self.wb.quick_look;
        let beside = quick_look || self.wb.code_beside();
        self.crowded = beside && ui.available_width() - sidebar - MAIN_LEAST < SIDE_LEAST;
        self.status_bar(ui);
        if self.sidebar_shown() {
            // Never narrower than its buttons: dragged to egui's 96 px, the environment's
            // and the tree's were cut off.
            let margins = egui::Frame::side_top_panel(ui.style())
                .total_margin()
                .sum()
                .x;
            let dark = ui.visuals().dark_mode;
            let frame =
                egui::Frame::side_top_panel(ui.style()).fill(crate::appearance::sidebar_fill(dark));
            let least = self.sidebar_min + margins;
            let most = (ui.available_width() - MAIN_LEAST).max(least);
            let sidebar = egui::Panel::left("sidebar")
                .default_size(260.0)
                .size_range(least..=most)
                .frame(frame);
            held(ui, "sidebar", sidebar, |ui| self.sidebar(ui));
        }
        if quick_look {
            self.quick_look_panel(ui);
        }
        egui::CentralPanel::default().show(ui, |ui| self.main_area(ui));
        if let Some(picked) = varedit::picked(ui.ctx()) {
            match picked {
                Picked::Set {
                    env,
                    name: Some(name),
                    value,
                } => {
                    // Picked from the names there, so it stays on its side.
                    if let Err(e) = self.wb.set_var(env.as_deref(), &name, &value, true) {
                        self.wb.fail(e);
                    }
                }
                Picked::Set {
                    env,
                    name: None,
                    value,
                } => {
                    // Secret unless unticked: selections are often tokens, which mustn't
                    // reach git unasked.
                    let kind = NameKind::NewVar {
                        env,
                        value,
                        secret: true,
                    };
                    self.wb.dialog = Some(Dialog::name(kind, ""));
                }
                Picked::Status(s) => self.wb.status = s,
            }
            // The status bar is already drawn.
            ui.ctx().request_repaint();
        }
        // Only a focused field can be typed in, so these are all that have history.
        if let Some(id) = ui.memory(|m| m.focused())
            && !self.edited.contains(&id)
        {
            self.edited.push(id);
        }
        // Editing turns a preview tab into a normal one, as in VS Code; so does using it:
        // the next request clicked in the tree took the place of a live stream's tab (the
        // stream went on, out of reach), a Send under way or a load test.
        let busy = |o: &&Open| {
            o.dirty()
                || self.wb.stream.as_ref().is_some_and(|s| s.path == o.path)
                || self.wb.pending.iter().any(|p| p.path == o.path)
                || self.wb.load.is_some()
        };
        if let Some(i) = self
            .wb
            .open
            .as_ref()
            .filter(busy)
            .and_then(|o| self.wb.tab_index(&o.path))
        {
            self.wb.tabs[i].preview = false;
        }
        self.dialog_ui(ui.ctx());
        self.env_editor_ui(ui.ctx());
        self.cookie_manager_ui(ui.ctx());
        if let Some(id) = self.focus_request.take() {
            ui.memory_mut(|m| m.request_focus(id));
        }
        self.settings_ui(ui.ctx());
    }
}

impl App {
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let shortcut = shortcut_label(ui.ctx(), &SETTINGS);
                if icon_button(ui, icon::SETTINGS, t("App settings"), None)
                    .on_hover_text(tf("Settings ({})", &[&shortcut]))
                    .clicked()
                {
                    self.wb.settings = true;
                }
                if self.wb.remote.is_set() {
                    let shape = if self.wb.syncing { icon::HOURGLASS } else { icon::REFRESH };
                    let hint = tf(
                        "Sync with {} on {}",
                        &[&self.wb.remote.path(), &self.wb.remote.provider.name()],
                    );
                    if icon_button(ui, shape, t("Sync"), None).on_hover_text(hint).clicked() {
                        self.wb.start_sync(&repaint(&ui.ctx().clone()), None);
                    }
                }
                let news = match &self.wb.update {
                    Update::Available(r) => Some((&r.version, t("{} is available"))),
                    Update::Installed(v) => Some((v, t("{} is installed and starts next time"))),
                    _ => None,
                };
                if let Some((version, hint)) = news {
                    let text = RichText::new(version).color(GREEN);
                    let button = named(ui.add(icon_text(ui, icon::UPDATE, text)), t("Update"), None);
                    if button.on_hover_text(tf(hint, &[version])).clicked() {
                        (self.wb.settings, self.wb.settings_tab) = (true, SettingsTab::Updates);
                    }
                }
                let proxy = match self.wb.network.proxy {
                    ProxyMode::System => t("System proxy"),
 ProxyMode::None => t("No proxy"),
 ProxyMode::Manual => t("Manual proxy"),
                    ProxyMode::Pac => "PAC",
                };
                let note = match self.wb.client.get() {
                    Some(Ok(c)) => c.note.as_deref(),
                    _ => None,
                };
                let mut label = RichText::new(proxy);
                if note.is_some() {
                    label = RichText::new(format!("{proxy} · {}", t("direct"))).color(ORANGE);
                }
                if self.wb.network.insecure {
                    label = RichText::new(format!("{proxy} · {}", t("TLS verify OFF"))).color(RED);
                }
                if ui
                    .add(icon_text(ui, icon::GLOBE, label))
                    .on_hover_text(note.unwrap_or(t("Network settings")))
                    .clicked()
                {
                    (self.wb.settings, self.wb.settings_tab) = (true, SettingsTab::Network);
                }
                ui.separator();
                let shown = !self.wb.hide_sidebar;
                let hint = match self.crowded {
                    true => t("The window is too narrow: the sidebar is back once the panel beside the request is closed"),
                    false => t("Show or hide collections and history, for more room"),
                };
                let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[2].0);
                // Greyed while it is out of the way, as Side by side is in a narrow window.
                let lit = self.sidebar_shown();
                let button = ui.add_enabled_ui(!self.crowded, |ui| {
                    icon_button(ui, icon::SIDEBAR, t("Sidebar"), Some(lit))
                });
                if (button.inner)
                    .on_hover_text(format!("{hint} ({key})"))
                    .on_disabled_hover_text(hint)
                    .clicked()
                {
                    self.wb.hide_sidebar = shown;
                    self.wb.save_state();
                }
                ui.separator();
                // Where the response goes: one place or the other, lit as it is laid out.
                // A show/hide toggle beside Side by side was lit with it and read as a
                // second place. Picking one shows a folded response there.
                let beside = self.wb.side_by_side && !self.narrow;
                let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[3].0);
                let mut pick = None;
                if icon_button(ui, icon::PANEL_BOTTOM, t("Response below"), Some(!beside))
                    .on_hover_text(format!("{} ({key})", t("The response under the request")))
                    .clicked()
                {
                    pick = Some(false);
                }
                let hint = match self.narrow {
                    true => t("The window is too narrow: the response is under the request until it is wider"),
                    false => t("The response beside the request"),
                };
                // Greyed while too narrow: lit, it looked on yet changed nothing.
                let button = ui.add_enabled_ui(!self.narrow, |ui| {
                    icon_button(ui, icon::COLUMNS, t("Side by side"), Some(beside))
                });
                if (button.inner)
                    .on_hover_text(format!("{hint} ({key})"))
                    .on_disabled_hover_text(hint)
                    .clicked()
                {
                    pick = Some(true);
                }
                if let Some(side) = pick {
                    (self.wb.side_by_side, self.wb.hide_response) = (side, false);
                    self.wb.save_state();
                }
                ui.separator();
                let mut stop_mock = false;
                if let Some(m) = &self.wb.mock {
                    dot(ui, GREEN);
                    let hover = tf(
                        "Answers with the saved examples of {}. Click to copy the URL.",
                        &[&m.folder],
                    );
                    if ui
                        .button(tf("Mock {}", &[&m.url]))
                        .on_hover_text(hover)
                        .clicked()
                    {
                        ui.ctx().copy_text(m.url.clone());
                        self.wb.status = t("Copied the mock server URL").into();
                    }
                    stop_mock = ui.add(icon_text(ui, icon::STOP, t("Stop"))).clicked();
                    ui.separator();
                }
                if stop_mock {
                    self.wb.mock = None;
                    self.wb.status = t("Mock server stopped").into();
                }
                // Always here: the pane has no other way in but the command palette.
                let label = match self.wb.capturing() {
                    // The system's traffic, not only what apps were set to send here.
                    Some(addr) if self.wb.capture.as_ref().is_some_and(|c| c.system) => {
                        dot(ui, GREEN);
                        let on = listening_on(self.wb.capture.as_ref(), addr);
                        tf("Capturing on {}, as the system proxy", &[&on])
                    }
                    Some(addr) => {
                        dot(ui, GREEN);
                        let on = listening_on(self.wb.capture.as_ref(), addr);
                        tf("Capturing on {}", &[&on])
                    }
                    None => t("Capture").into(),
                };
                if ui
                    .button(label)
                    .on_hover_text(t("Capture what apps send through a local HTTP or SOCKS proxy"))
                    .clicked()
                {
                    (self.wb.capture_shown, self.wb.runner_shown, self.wb.folder_shown) = (true, false, false);
                }
                ui.separator();
                // Before the path, which pushed it out of sight. A message fades; an error
                // stays, red, until dismissed or replaced.
                if self.wb.status_since.0 != self.wb.status {
                    self.wb.status_since = (self.wb.status.clone(), Instant::now());
                }
                let failed = !self.wb.status.is_empty() && self.wb.status == self.wb.failed;
                let left = STATUS_FADE.saturating_sub(self.wb.status_since.1.elapsed());
                if !failed && left.is_zero() {
                    self.wb.status.clear();
                }
                if !self.wb.status.is_empty() && !failed {
                    ui.label(&self.wb.status);
                    ui.ctx().request_repaint_after(left);
                    ui.separator();
                }
                if let Some(m) = memory_stats::memory_stats() {
                    ui.weak(format!("RAM {:.0} MB", mb(m.physical_mem)))
                        .on_hover_text(format!(
                            "private {:.0} MB\n{}",
                            mb(m.virtual_mem),
                            self.renderer
                        ));
                    ui.separator();
                }
                // An error has a cell of its own at the right end: beside RAM it read as
                // part of it. Laid out from the right so it keeps its room and the path
                // gives way, cut short, instead.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if failed {
                        if icon_button(ui, icon::X, t("Dismiss"), None)
                            .on_hover_text(t("Dismiss"))
                            .clicked()
                        {
                            self.wb.status.clear();
                        }
                        let text = RichText::new(&self.wb.status).color(RED);
                        ui.add(egui::Label::new(text).truncate());
                        ui.separator();
                    }
                    let root = self.wb.ws.root.display().to_string();
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(root).weak()).truncate());
                    });
                });
            });
        });
    }

    /// Whether the top row is the window's title bar now: not in full screen, where the
    /// Mac hides the traffic lights.
    fn title_bar(&self, ctx: &egui::Context) -> bool {
        self.in_title_bar && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        // Under the traffic lights, as Finder's and Xcode's sidebars start.
        let title_bar = self.title_bar(ui.ctx());
        if title_bar {
            title_bar_drag(ui, ui.max_rect().with_max_y(crate::appearance::TITLE_BAR));
        }
        ui.add_space(if title_bar {
            crate::appearance::TITLE_BAR
        } else {
            6.0
        });
        ui.horizontal(|ui| {
            // A sidebar's section header, as Finder's "Favourites".
            ui.label(RichText::new(t("Environment")).size(11.0).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(t("Globals"))
                    .on_hover_text(t("Variables available in every environment"))
                    .clicked()
                {
                    self.open_env_editor(None, &[]);
                }
            });
        });
        let env_row = ui.horizontal(|ui| {
            self.env_combo(ui);
            if let Some(name) = self.wb.active_env.clone() {
                let colour = square_button(ui, t("Environment colour"), None)
                    .on_hover_text(t("Colour this environment, e.g. prod in red"));
                let fill = self.env_color().unwrap_or(Color32::GRAY);
                (ui.painter()).circle_filled(colour.rect.center(), DOT + 1.0, fill);
                egui::Popup::menu(&colour).show(|ui| {
                    let mut pick = |ui: &mut egui::Ui, label: RichText, rgb: Option<[u8; 3]>| {
                        if ui.button(label).clicked() {
                            match rgb {
                                Some(rgb) => self.wb.env_colors.insert(name.clone(), rgb),
                                None => self.wb.env_colors.remove(&name),
                            };
                            self.wb.save_state();
                            ui.close();
                        }
                    };
                    for (label, c) in ENV_COLORS {
                        pick(
                            ui,
                            RichText::new(format!("● {}", t(label))).color(c),
                            Some([c.r(), c.g(), c.b()]),
                        );
                    }
                    pick(ui, RichText::new(t("None")), None);
                });
            }
            if let Some(name) = self.wb.active_env.clone()
                && icon_button(ui, icon::PENCIL, t("Edit"), None)
                    .on_hover_text(format!(
                        "{} ({})",
                        t("Edit this environment's variables"),
                        shortcut_label(ui.ctx(), &EDIT_ENV)
                    ))
                    .clicked()
            {
                self.open_env_editor(Some(name), &[]);
            }
            let on = self.wb.quick_look;
            if icon_button(ui, icon::EYE, t("Quick look"), Some(on))
                .on_hover_text(t("Quick look: every variable in scope"))
                .clicked()
            {
                self.wb.quick_look = !on;
            }
        });
        // Rows lay out past a narrow panel's edge, so each is as wide as its buttons.
        self.sidebar_min = env_row.response.rect.width();
        ui.separator();
        segmented(ui, |ui| {
            selectable_value(
                ui,
                &mut self.wb.show_history,
                false,
                RichText::new(t("Collections")).strong(),
            );
            selectable_value(
                ui,
                &mut self.wb.show_history,
                true,
                RichText::new(t("History")).strong(),
            );
        });
        if self.wb.show_history {
            self.history_ui(ui);
            return;
        }
        let tools = ui.horizontal(|ui| {
            let root = self.wb.ws.collections();
            let shortcut = shortcut_label(ui.ctx(), &NEW_REQUEST);
            if icon_button(ui, icon::FILE_PLUS, t("New request"), None)
                .on_hover_text(tf("New request ({})", &[&shortcut]))
                .clicked()
            {
                self.wb.new_request();
            }
            // A collection is a top-level folder: its settings, Run, mock and Postman copy
            // are a collection's, and a Postman import lands as one.
            if icon_button(ui, icon::LAYERS_PLUS, t("New collection"), None)
                .on_hover_text(t(
                    "New collection: requests with their own variables, auth and scripts",
                ))
                .clicked()
            {
                self.wb.dialog = Some(Dialog::name(NameKind::NewFolder(root.clone()), ""));
            }
            // Out in the open: in the ⋯ menu only, a first-time user never found it.
            let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[1].0);
            if icon_button(ui, icon::DOWNLOAD, t("Import…"), None)
                .on_hover_text(tf("Import: Postman, OpenAPI, Insomnia, HAR ({})", &[&key]))
                .clicked()
            {
                self.act(Action::ImportAny);
            }
            let more =
                icon_button(ui, icon::MORE, t("More"), None).on_hover_text(t("All collections"));
            egui::Popup::menu(&more).show(|ui| {
                match copy_export_menus(ui) {
                    Some((format, false)) => self.copy_as(&root, format, ui.ctx()),
                    Some((format, true)) => self.export_dialog(&root, format),
                    None => {}
                }
                if (ui.add(menu_item(ui, Some(icon::SERVER), t("Start mock server")))).clicked() {
                    self.wb.start_mock(root.clone(), &repaint(ui.ctx()));
                    ui.close();
                }
                ui.separator();
                let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[1].0);
                if (ui.add(menu_item(ui, Some(icon::DOWNLOAD), t("Import…")).shortcut_text(key)))
                    .on_hover_text(t(
                        "A Postman collection or environment, or an OpenAPI/Swagger spec",
                    ))
                    .clicked()
                {
                    self.wb.dialog = Some(Dialog::Paste {
                        text: String::new(),
                        note: String::new(),
                    });
                    ui.close();
                }
            });
            if icon_button(ui, icon::PLAY, t("Run all collections"), None)
                .on_hover_text(t("Run all collections"))
                .clicked()
            {
                self.wb.open_runner(root);
            }
        });
        self.sidebar_min = self.sidebar_min.max(tools.response.rect.width());
        if !self.wb.tree.is_empty() {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let clear = !self.wb.tree_filter.is_empty()
                        && icon_button(ui, icon::X, t("Clear"), None)
                            .on_hover_text(t("Clear"))
                            .clicked();
                    let filter = ui.add(
                        egui::TextEdit::singleline(&mut self.wb.tree_filter)
                            // Not an auto id: the × appearing would change it and drop focus.
                            .id(egui::Id::new("tree-filter"))
                            .hint_text(t("Filter by name"))
                            .desired_width(f32::INFINITY),
                    );
                    let switch = shortcut_label(ui.ctx(), &SWITCH);
                    let filter = filter
                        .on_hover_text(tf("{} jumps to any request or environment", &[&switch]));
                    // Escape leaves the box, and clears it like a search field.
                    if clear || (filter.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape))) {
                        self.wb.tree_filter.clear();
                    }
                });
            });
        }
        let mut actions = Vec::new();
        let mut rows = Vec::new();
        let open = self.wb.open.as_ref().map(|o| o.path.clone());
        let query = self.wb.tree_filter.trim().to_lowercase();
        let found;
        let nodes = if query.is_empty() {
            &self.wb.tree
        } else {
            found = filtered(&self.wb.tree, &query);
            &found
        };
        let reveal = self.wb.reveal.take();
        let expand =
            |p: &Path| !query.is_empty() || reveal.as_ref().is_some_and(|r| r.starts_with(p));
        let (mut create, mut import) = (false, false);
        let tree = egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                if self.wb.tree.is_empty() {
                    ui.weak(t("No requests yet."));
                    create = ui
                        .add(icon_text(ui, icon::FILE_PLUS, t("New request")))
                        .clicked();
                    import = (ui.add(icon_text(ui, icon::DOWNLOAD, t("Import…")))).clicked();
                } else if nodes.is_empty() {
                    ui.weak(t("Nothing matches."));
                }
                let collections = self.wb.ws.collections();
                let view = TreeView {
                    root: &collections,
                    open: open.as_deref(),
                    folder: self.wb.tree_folder.as_deref(),
                    picked: &self.wb.tree_picked,
                    statuses: &self.wb.statuses,
                    expand: &expand,
                };
                tree_ui(ui, nodes, &view, &mut rows, &mut actions);
                // The empty space under the tree takes a drop to the top level.
                let size = egui::vec2(ui.available_width(), ui.available_height().max(24.0));
                let rest = ui.allocate_response(size, egui::Sense::hover());
                tree_drop(
                    ui,
                    &rows,
                    rest.rect,
                    &self.wb.ws.collections(),
                    &mut actions,
                );
            });
        if import {
            self.act(Action::ImportAny);
        }
        if create {
            self.wb.new_request();
        }
        let click = ui.input(|i| {
            i.pointer
                .primary_clicked()
                .then_some(i.pointer.interact_pos())
        });
        if let Some(pos) = click.flatten() {
            self.wb.tree_focus = tree.inner_rect.contains(pos);
        }
        // What is being dragged follows the pointer, on a backing of its own: bare text
        // ran over the rows' names.
        if let Some(held) = egui::DragAndDrop::payload::<Vec<PathBuf>>(ui.ctx())
            && let Some(pos) = ui.ctx().pointer_interact_pos()
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let text = match held.as_slice() {
                [one] => self.wb.name_of(one),
                all => tf("{} items", &[&all.len()]),
            };
            egui::Area::new(egui::Id::new("tree-drag"))
                .order(egui::Order::Tooltip)
                .fixed_pos(pos + egui::vec2(14.0, -10.0))
                .interactable(false)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.add(egui::Label::new(text).selectable(false).extend());
                    });
                });
        }
        for action in actions {
            match action {
                TreeAction::Open(path, pin) => {
                    self.wb.tree_picked.clear();
                    self.wb.activate(path, pin);
                }
                TreeAction::OpenNew(path) => {
                    // Its tab first, as reopen_tab does: activate would reuse a preview tab.
                    if self.wb.tab_index(&path).is_none() {
                        let shown =
                            (self.wb.open.as_ref()).and_then(|o| self.wb.tab_index(&o.path));
                        let at = shown.map_or(self.wb.tabs.len(), |i| i + 1);
                        self.wb.tabs.insert(at, Tab::new(path.clone(), false));
                    }
                    self.wb.tree_picked.clear();
                    self.wb.activate(path, true);
                }
                TreeAction::Folder(path) => self.wb.tree_folder = Some(path),
                TreeAction::Pick(path) => {
                    // The open request was the one picked so far.
                    if self.wb.tree_picked.is_empty()
                        && let Some(open) = open.clone().filter(|o| *o != path)
                    {
                        self.wb.tree_picked.push(open);
                    }
                    match self.wb.tree_picked.iter().position(|p| *p == path) {
                        Some(i) => drop(self.wb.tree_picked.remove(i)),
                        None => self.wb.tree_picked.push(path),
                    }
                }
                TreeAction::PickTo(path) => {
                    let anchor = self.wb.tree_picked.last().cloned().or(open.clone());
                    let at = |p: &Path| rows.iter().position(|r| r.path == p);
                    self.wb.tree_picked = match anchor.as_deref().and_then(at).zip(at(&path)) {
                        // Requests only: a folder in between would take all it holds along.
                        Some((a, b)) => (rows[a.min(b)..=a.max(b)].iter())
                            .filter(|r| r.folder.is_none())
                            .map(|r| r.path.clone())
                            .collect(),
                        None => vec![path],
                    };
                    // Last stays the anchor for the next Shift+click.
                    if let Some(anchor) = anchor.filter(|a| self.wb.tree_picked.contains(a)) {
                        self.wb.tree_picked.retain(|p| *p != anchor);
                        self.wb.tree_picked.push(anchor);
                    }
                }
                TreeAction::Drag(path) => {
                    let held = match self.wb.tree_picked.contains(&path) {
                        // In the tree's order, so they land in it.
                        true => outermost(
                            &(rows.iter())
                                .filter(|r| self.wb.tree_picked.contains(&r.path))
                                .map(|r| r.path.clone())
                                .collect::<Vec<_>>(),
                        ),
                        false => vec![path],
                    };
                    egui::DragAndDrop::set_payload(ui.ctx(), held);
                }
                TreeAction::Dialog(d) => self.wb.dialog = Some(d),
                TreeAction::Duplicate(path) => self.wb.duplicate(&path),
                TreeAction::Run(path) => self.wb.open_runner(path),
                TreeAction::FolderPage(dir) => self.wb.open_folder_editor(dir),
                TreeAction::FolderSettings(dir) => {
                    self.wb.open_folder_editor(dir.clone());
                    // Ready to type into the blank row, like the environment editor.
                    if let Some(ed) = self.wb.folders.get_mut(self.wb.folder_at)
                        && ed.dir == dir
                    {
                        ed.tab = FolderTab::Vars;
                        let row = ed.folder.vars.len();
                        self.focus_request = Some(egui::Id::new(("folder-vars", row, 0)));
                    }
                }
                TreeAction::Copy(dir, format) => self.copy_as(&dir, format, ui.ctx()),
                TreeAction::Export(dir, format) => self.export_dialog(&dir, format),
                TreeAction::Mock(dir) => self.wb.start_mock(dir, &repaint(ui.ctx())),
                TreeAction::Sort(dir, by, descending) => {
                    let sorted = self.wb.ws.load_folder(&dir).and_then(|mut f| {
                        (f.sort, f.descending) = (by, descending);
                        self.wb.ws.save_folder(&dir, &f)
                    });
                    match sorted {
                        Ok(()) => self.wb.reload(),
                        Err(e) => self.wb.fail(e),
                    }
                }
                TreeAction::Move(paths, folder) => {
                    let moves = (paths.into_iter())
                        .map(|p| {
                            let moved = self.wb.ws.move_into(&p, &folder);
                            (p, moved)
                        })
                        .collect();
                    self.moved(moves);
                }
                TreeAction::Place(paths, mut target, mut after) => {
                    let mut moves = Vec::new();
                    for p in paths {
                        let moved = self.wb.ws.place(&p, &target, after);
                        // Each goes after the one before, so they keep their order.
                        if let Ok(new) = &moved {
                            (target, after) = (new.clone(), true);
                        }
                        moves.push((p, moved));
                    }
                    self.moved(moves);
                }
            }
        }
    }

    /// For Postman's Import > Raw text.
    fn copy_as(&mut self, dir: &Path, format: Format, ctx: &egui::Context) {
        let (file, _) = format.file("API");
        let vars = (
            &self.wb.globals,
            &self.wb.vars,
            self.wb.active_env.as_deref(),
        );
        self.wb.status = match format.text(&self.wb.ws, dir, Path::new(&file), vars) {
            Ok((text, left)) => {
                ctx.copy_text(text);
                tf("Copied as {}{}", &[&format.name(), &left])
            }
            Err(e) => e,
        };
    }

    fn capture_ui(&mut self, ui: &mut egui::Ui) {
        let listening = self.wb.capturing();
        let view =
            (self.wb.capture).get_or_insert_with(|| capture_view(&repaint(ui.ctx()), &self.wb.ws));
        let decrypting = view.controls.decrypt.lock().unwrap().is_some();
        let (pointing, open) = (view.system, view.open);
        let (mut let_in, mut port_set) = (None, None);
        let (mut start, mut stop, mut export, mut open_as) = (false, false, false, None);
        let (mut decrypt, mut export_ca, mut system) = (None, false, None);
        // Wrapped: in a window narrower than the row its end, the HTTPS switch and the CA
        // export, was past the edge with nothing to bring it back.
        ui.horizontal_wrapped(|ui| {
            ui.heading(t("Capture"));
            ui.add_space(8.0);
            // While listening, the address shows the port.
            if listening.is_none() {
                ui.label(t("Port"));
                // Typed, not dragged: a port is a number to pick, not a slider.
                let mut port = view.port;
                let typed = ui
                    .add(egui::DragValue::new(&mut port).speed(0.0).range(1..=65535))
                    .on_hover_text(t(
                        "Apps set to this port find the capture there after every start",
                    ));
                if typed.changed() {
                    view.port = port;
                    port_set = Some(port);
                }
            }
            match listening {
                Some(addr) => {
                    dot(ui, GREEN);
                    let on = listening_on(Some(&*view), addr);
                    ui.label(tf("Listening on {}", &[&on]));
                    if icon_button(ui, icon::COPY, t("Copy the address"), None)
                        .on_hover_text(t("Copy the address"))
                        .clicked()
                    {
                        ui.ctx().copy_text(addr.to_string());
                    }
                    stop = ui.add(icon_text(ui, icon::STOP, t("Stop"))).clicked();
                }
                None => start = ui.add(primary(t("Start capturing"))).clicked(),
            }
            let mut on = open;
            let tick = egui::Checkbox::new(&mut on, t("Other devices too"));
            if ui
                .add_enabled(listening.is_none(), tick)
                .on_hover_text(t(
                    "Listens on every network interface, not only 127.0.0.1, so WSL, a VM or a phone can use it. Anyone who can reach this machine can then send through it; Windows may ask to let apitool accept connections.",
                ))
                .on_disabled_hover_text(t("Stop first: it applies when capturing starts"))
                .changed()
            {
                let_in = Some(on);
            }
            let mut on = pointing;
            let tick = egui::Checkbox::new(&mut on, t("Use as the system proxy"));
            if ui
                .add_enabled(listening.is_some(), tick)
                .on_hover_text(t(
                    "Points the system's HTTP and HTTPS proxy here; Stop or quitting puts back what was set",
                ))
                .on_disabled_hover_text(t("Start capturing first"))
                .changed()
            {
                system = Some(on);
            }
            ui.separator();
            let mut on = decrypting;
            if ui
                .checkbox(&mut on, t("Decrypt HTTPS"))
                .on_hover_text(t(
                    "Reads HTTPS too: each host gets a certificate from apitool's CA, which apps must trust",
                ))
                .changed()
            {
                decrypt = Some(on);
            }
            export_ca = ui
                .button(t("Export CA certificate…"))
                .on_hover_text(t(
                    "Add it to the trusted roots of the system (Keychain Access, certmgr) or of the app",
                ))
                .clicked();
        });
        let port = self.wb.capture.as_ref().map_or(9090, |v| v.port);
        let addr = listening.map_or(format!("127.0.0.1:{port}"), |a| a.to_string());
        let hint = match decrypting {
            false => t(
                "Set {} as the HTTP or SOCKS proxy of an app or of the system: what it sends shows here, forwarded with apitool's network settings. HTTPS shows as tunnels, their host and size only.",
            ),
            true => t(
                "Set {} as the HTTP or SOCKS proxy of an app or of the system: what it sends shows here, forwarded with apitool's network settings. HTTPS is decrypted: an app that doesn't trust apitool's CA fails to connect.",
            ),
        };
        ui.weak(fill(hint, &[&addr]));
        if let (true, Some(addr)) = (open, listening) {
            let lan = self
                .wb
                .capture
                .as_ref()
                .and_then(|v| v.server.as_ref()?.lan);
            let lan = lan.map_or(t("this machine's address").to_owned(), |ip| ip.to_string());
            let port = addr.port();
            ui.weak(tf(
                "From another device or a VM: {}:{}. From WSL 2: the Windows host's address, which `ip route show default | cut -d' ' -f3` prints in WSL, port {}; with mirrored networking, 127.0.0.1 works as is.",
                &[&lan, &port, &port],
            ));
        }
        if decrypting && let Some(view) = &mut self.wb.capture {
            let lan = (view.server.as_ref()).and_then(|s| s.lan);
            let lan = lan.map_or(t("this machine's address").to_owned(), |ip| ip.to_string());
            let port = listening.map_or(view.port, |a| a.port());
            let shown = egui::CollapsingHeader::new(t("Trusting apitool's CA"))
                .id_salt("capture-trust")
                .show(ui, |ui| {
                    if view.renewed {
                        ui.colored_label(ORANGE, t(
                            "This is a new CA. Take the old one back first (each tab shows how), then export and trust this one: both have the same name, so taking one back by name removes both.",
                        ));
                    }
                    let copied =
                        trust_ui(ui, &mut view.trust, view.ca_file.as_deref(), port, &lan);
                    ui.separator();
                    let renew = (ui.button(t("Make a new CA")))
                        .on_hover_text(t(
                            "If its key may have got out. Every app that trusts the old one stops connecting until it trusts the new one.",
                        ))
                        .clicked();
                    (copied, renew)
                })
                .body_returned;
            match shown {
                Some((_, true)) => self.wb.dialog = Some(Dialog::Confirm(Doomed::Ca)),
                Some((true, _)) => self.wb.status = t("Copied the command").into(),
                _ => {}
            }
        }
        if let Some(on) = let_in
            && let Some(view) = &mut self.wb.capture
        {
            view.open = on;
            if let Err(e) = self.wb.ws.save_capture_open(on) {
                self.wb.fail(e);
            }
        }
        if let Some(port) = port_set
            && let Err(e) = self.wb.ws.save_capture_port(port)
        {
            self.wb.fail(e);
        }
        if let Some(view) = &self.wb.capture {
            let mut rules = view.controls.rules.lock().unwrap();
            let on = rules.iter().filter(|r| r.on).count();
            let edited = egui::CollapsingHeader::new(tf("Rules ({} on)", &[&on]))
                .id_salt("capture-rules")
                .show(ui, |ui| rules_ui(ui, &mut rules))
                .body_returned
                .unwrap_or(false);
            let json = edited.then(|| serde_json::to_string(&*rules).unwrap_or_default());
            drop(rules);
            if let Some(json) = json
                && let Err(e) = self.wb.ws.save_capture_rules(&json)
            {
                self.wb.fail(e);
            }
        }
        if let Some(view) = &self.wb.capture {
            let mut paused = view.controls.paused.lock().unwrap();
            let waiting = paused.len().saturating_sub(1);
            let (mut go, mut abort) = (false, false);
            if let Some(held) = paused.first_mut() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        dot(ui, ORANGE);
                        ui.strong(match held.response {
                            false => t("Held at a breakpoint: the request"),
                            true => t("Held at a breakpoint: the answer"),
                        });
                        if waiting > 0 {
                            ui.weak(tf("{} more waiting", &[&waiting]));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            go = ui.add(primary(t("Continue"))).clicked();
                            abort = (ui.button(t("Abort")))
                                .on_hover_text(t("The app gets a 502 instead"))
                                .clicked();
                        });
                    });
                    ui.weak(t(
                        "Edit it, then Continue: the first line, a header a line, a blank line, the body.",
                    ));
                    egui::ScrollArea::vertical()
                        .id_salt("capture-paused")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            let edit = egui::TextEdit::multiline(&mut held.text)
                                .id_salt(("capture-paused", held.id, held.response))
                                .code_editor()
                                .desired_width(f32::INFINITY);
                            ui.add(edit);
                        });
                });
            }
            if go {
                paused.remove(0).resume();
            } else if abort {
                paused.remove(0);
            }
        }
        if let Some(CaptureView {
            flows,
            filter,
            picked,
            shown_as,
            conns_shown,
            conns,
            ..
        }) = &mut self.wb.capture
        {
            ui.horizontal(|ui| {
                selectable_value(ui, conns_shown, false, t("Flows"));
                selectable_value(ui, conns_shown, true, t("Connections"))
                    .on_hover_text(t(
                        "Every TCP and UDP connection the OS lists, by process: no proxy needed, no byte counts",
                    ));
                ui.separator();
                if *conns_shown {
                    let listed = conns.list.as_ref().and_then(|l| l.as_ref().ok());
                    ui.weak(tf("{} connections", &[&listed.map_or(0, Vec::len)]));
                } else {
                    ui.weak(tf("{} flows", &[&flows.with(<[_]>::len)]));
                    if icon_button(ui, icon::ERASER, t("Clear"), None)
                        .on_hover_text(t("Clear"))
                        .clicked()
                    {
                        flows.clear();
                    }
                    export = icon_button(ui, icon::EXPORT, t("Export as HAR…"), None)
                        .on_hover_text(t("Export as HAR…"))
                        .clicked();
                }
                let hint = match *conns_shown {
                    true => t("Filter by process, address or state"),
                    false => t("Filter by URL or method"),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::TextEdit::singleline(filter)
                            .hint_text(hint)
                            .desired_width(200.0),
                    );
                });
            });
            ui.separator();
            if *conns_shown {
                let ctx = ui.ctx().clone();
                conns.refresh(move || ctx.request_repaint());
                conns_list(ui, conns, filter);
            } else {
                open_as = flows.with(|list| flow_list(ui, list, filter, picked, shown_as));
            }
        }
        if start {
            self.wb.start_capture(&repaint(&ui.ctx().clone()));
        }
        let ca = match (decrypt, export_ca) {
            (Some(true), _) | (_, true) => match self.wb.capture_ca() {
                Ok(ca) => Some(ca),
                Err(e) => return self.wb.fail(e),
            },
            _ => None,
        };
        // Ticked, `ca` is the CA; unticked, None.
        if let (Some(_), Some(view)) = (decrypt, &self.wb.capture) {
            *view.controls.decrypt.lock().unwrap() = ca.clone();
        }
        if export_ca
            && let Some(ca) = ca
            // .crt: what Windows opens by double-click, and Debian's update-ca-certificates
            // and Android's installer take; PEM inside, as all of them read.
            && let Some(to) = pick_file("apitool-capture-ca.crt", &[("PEM", &["crt", "pem"])], true)
        {
            match std::fs::write(&to, ca.pem()) {
                Ok(()) => {
                    self.wb.status = tf("Saved {}", &[&to]);
                    if let Some(view) = &mut self.wb.capture {
                        view.ca_file = Some(to);
                    }
                }
                Err(e) => self.wb.fail(format!("{to}: {e}")),
            }
        }
        match (system, listening) {
            (Some(true), Some(addr)) => match self.wb.point_system_proxy(addr) {
                Ok(()) => {
                    if let Some(view) = &mut self.wb.capture {
                        view.system = true;
                    }
                    self.wb.status = tf("The system proxy points at {}", &[&addr]);
                }
                Err(e) => self.wb.fail(tf("Setting the system proxy: {}", &[&e])),
            },
            (Some(false), _) => self.wb.restore_system_proxy(),
            _ => {}
        }
        if stop {
            if let Some(view) = &mut self.wb.capture {
                view.server = None;
                // Their exchanges went with the server.
                view.controls.paused.lock().unwrap().clear();
            }
            self.wb.status = t("Capture stopped").into();
            // After: a failure to put it back is the message that stays.
            self.wb.restore_system_proxy();
        }
        if export && let Some(to) = pick_file("capture.har", &[("HAR", &["har", "json"])], true) {
            self.wb.export_capture(Path::new(&to));
        }
        if let Some((name, request)) = open_as {
            let kind = NameKind::Captured {
                folder: self.wb.ws.collections(),
                request: Box::new(request),
            };
            self.wb.dialog = Some(Dialog::name(kind, name));
        }
    }

    fn history_ui(&mut self, ui: &mut egui::Ui) {
        let mut restore = None;
        if !self.wb.history.is_empty() {
            ui.horizontal(|ui| {
                ui.weak(t("Click to load what was sent."));
                // Up to 200 requests with no undo: asked first. A second click on a button
                // that turned red in place was missed, or clicked through.
                if icon_button(ui, icon::TRASH, t("Clear"), None)
                    .on_hover_text(t("Clear history"))
                    .clicked()
                {
                    self.wb.dialog = Some(Dialog::Confirm(Doomed::History));
                }
            });
            ui.add(
                egui::TextEdit::singleline(&mut self.wb.history_filter)
                    .hint_text(t("Filter by name or URL"))
                    .desired_width(f32::INFINITY),
            );
        }
        let query = self.wb.history_filter.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                if self.wb.history.is_empty() {
                    ui.weak(t("Requests you send show up here."));
                }
                let mut shown = 0;
                for (i, e) in self.wb.history.iter().enumerate().rev() {
                    let name = e.display();
                    let hit = |s: &str| s.to_lowercase().contains(&query);
                    if !query.is_empty() && !hit(&name) && !hit(&e.request.url) {
                        continue;
                    }
                    shown += 1;
                    let method = &e.request.method;
                    let row = ui.horizontal(|ui| {
                        method_badge(ui, method, 4);
                        let status = match e.status {
                            0 => "ERR".to_owned(),
                            s => s.to_string(),
                        };
                        ui.label(
                            RichText::new(status)
                                .monospace()
                                .small()
                                .color(status_color(e.status)),
                        );
                        // On the row: sends of one request were identical rows until hovered.
                        let right = egui::Layout::right_to_left(egui::Align::Center);
                        ui.with_layout(right, |ui| {
                            ui.label(RichText::new(ago(e.at)).small().weak());
                            let left = egui::Layout::left_to_right(egui::Align::Center);
                            ui.with_layout(left, |ui| {
                                let name = egui::Label::new(name).truncate();
                                ui.add(name.sense(egui::Sense::click()))
                            })
                            .inner
                        })
                        .inner
                    });
                    let note = match e.body_dropped {
                        true => format!("\n{}", t("Body was too large to keep")),
                        false => String::new(),
                    };
                    let hover = format!("{}\n{} ms{note}", e.request.url, e.ms);
                    if row.inner.on_hover_text(hover).clicked() {
                        restore = Some(i);
                    }
                }
                if shown == 0 && !self.wb.history.is_empty() {
                    ui.weak(t("Nothing matches."));
                }
            });
        if let Some(i) = restore {
            let e = &self.wb.history[i];
            match self.wb.ws.request_path(&e.path) {
                Ok(path) if self.wb.ws.exists(&path) => {
                    let mut draft = Box::new(e.request.clone());
                    // Renamed since, it isn't an edit to bring back.
                    draft.name = self.wb.name_of(&path);
                    self.wb.restore(path, draft);
                }
                _ => {
                    let name = e.display();
                    self.wb.status = tf("\"{}\" no longer exists", &[&name]);
                }
            }
        }
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        enum Menu {
            Duplicate,
            Others,
            Right,
            All,
            Reopen,
        }
        // No request tab is lit while the runner's, the capture's or a folder's chip is.
        let runner = self
            .wb
            .runner
            .as_ref()
            .filter(|_| self.wb.runner_shown)
            .is_some();
        let folder = self.wb.folder_shown && self.wb.folder_editor().is_some();
        let active = self
            .wb
            .open
            .as_ref()
            .map(|o| o.path.clone())
            .filter(|_| !runner && !self.wb.capture_shown && !folder);
        let (mut show, mut close, mut menu) = (None, None, None);
        let (mut show_runner, mut close_runner) = (false, false);
        let (mut show_capture, mut close_capture) = (false, false);
        let (mut show_folder, mut close_folder) = (None, None);
        // No scroll bar under the tabs, as in Postman and the browsers: a bar there was a
        // thick stripe through the title bar, and a mouse wheel didn't move it. The wheel
        // scrolls the strip, the tab picked is brought into view, and a list at the end
        // reaches every tab while they don't all fit.
        let (overflow_id, seen_id) = (egui::Id::new("tabs-overflow"), egui::Id::new("tabs-seen"));
        let overflow = ui.data(|d| d.get_temp(overflow_id)).unwrap_or(false);
        let mut listed = None;
        ui.horizontal(|ui| {
            ui.style_mut().always_scroll_the_only_direction = true;
            let list_width = button_height(ui) + ui.spacing().item_spacing.x;
            let room = ui.available_width() - if overflow { list_width } else { 0.0 };
            let strip = egui::ScrollArea::horizontal()
                .max_width(room)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (i, ed) in self.wb.folders.iter().enumerate() {
                            let unsaved = (ed.folder != ed.saved).then_some(ORANGE);
                            let lit = folder
                                && i == self.wb.folder_at
                                && !runner
                                && !self.wb.capture_shown;
                            // As its page's heading, as the runner's chip is "Run: …".
                            let name = match ed.dir.parent() == Some(&self.wb.ws.collections()) {
                                true => tf("Collection: {}", &[&ed.name]),
                                false => tf("Folder: {}", &[&ed.name]),
                            };
                            if tab_label(ui, lit, name, unsaved).clicked() {
                                show_folder = Some(i);
                            }
                            let x = tab_close(ui, t("Close the folder settings"))
                                .on_hover_text(t("Close the folder settings"));
                            if x.clicked() {
                                close_folder = Some(i);
                            }
                            ui.separator();
                        }
                        if self.wb.capture_shown || self.wb.capture.is_some() {
                            if self.wb.capture.as_ref().is_some_and(|c| c.server.is_some()) {
                                dot(ui, GREEN);
                            }
                            show_capture =
                                tab_label(ui, self.wb.capture_shown, t("Capture"), None).clicked();
                            close_capture = tab_close(ui, t("Close the capture"))
                                .on_hover_text(t("Stops capturing and drops what it captured"))
                                .clicked();
                            ui.separator();
                        }
                        if let Some(view) = &self.wb.runner {
                            if view.run.as_ref().is_some_and(RunState::running) {
                                ui.spinner();
                            }
                            let text = tf("Run: {}", &[&view.title]);
                            show_runner = tab_label(ui, runner, text, None).clicked();
                            close_runner = tab_close(ui, t("Close the runner"))
                                .on_hover_text(t("Close the runner"))
                                .clicked();
                            ui.separator();
                        }
                        for (i, tab) in self.wb.tabs.iter().enumerate() {
                            let is_active = active.as_ref() == Some(&tab.path);
                            let open = match &tab.parked {
                                _ if is_active => self.wb.open.as_ref(),
                                Some(p) => Some(&p.open),
                                None => None,
                            };
                            // The whole tab lit, method and × too: the name alone read as one more
                            // button in the strip. Painted under it once its size is known.
                            let under = ui.painter().add(egui::Shape::Noop);
                            let mut whole = egui::Rect::NOTHING;
                            if let Some(o) = open {
                                let m = &o.draft.method;
                                whole = method_badge(ui, m, 0).rect;
                            }
                            let mut text = RichText::new(self.wb.name_of(&tab.path));
                            if tab.preview {
                                text = text.italics();
                            }
                            let unsaved = open.is_some_and(Open::dirty).then_some(ORANGE);
                            let label = tab_label(ui, is_active, text, unsaved)
                                .on_hover_text(self.wb.ws.display_name(&tab.path));
                            if label.clicked() {
                                show = Some(tab.path.clone());
                            }
                            label.context_menu(|ui| {
                                let ctx = ui.ctx().clone();
                                let shortcut = |s| shortcut_label(&ctx, s);
                                let item =
                                    menu_item(ui, Some(icon::COPY_PLUS), t("Duplicate request"))
                                        .shortcut_text(shortcut(&DUPLICATE));
                                if ui.add(item).clicked() {
                                    menu = Some((i, Menu::Duplicate));
                                }
                                ui.separator();
                                let item = menu_item(ui, Some(icon::X), t("Close tab"))
                                    .shortcut_text(shortcut(&CLOSE_TAB));
                                if ui.add(item).clicked() {
                                    close = Some(tab.path.clone());
                                }
                                for (label, action) in [
                                    (t("Close other tabs"), Menu::Others),
                                    (t("Close tabs to the right"), Menu::Right),
                                    (t("Close all tabs"), Menu::All),
                                ] {
                                    // One × says closing for the group; the words say which.
                                    if ui.add(menu_item(ui, None, label)).clicked() {
                                        menu = Some((i, action));
                                    }
                                }
                                ui.separator();
                                let item = menu_item(ui, Some(icon::UNDO), t("Reopen closed tab"))
                                    .shortcut_text(shortcut(&REOPEN_TAB));
                                if ui.add_enabled(!self.wb.closed.is_empty(), item).clicked() {
                                    menu = Some((i, Menu::Reopen));
                                }
                            });
                            let key = shortcut_label(ui.ctx(), &CLOSE_TAB);
                            let x = tab_close(ui, t("Close tab"))
                                .on_hover_text(tf("Close ({})", &[&key]));
                            if x.clicked() || label.middle_clicked() {
                                close = Some(tab.path.clone());
                            }
                            if is_active {
                                let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.35);
                                let rect = whole.union(label.rect).union(x.rect).expand(2.0);
                                let shape = egui::Shape::rect_filled(rect, 4.0, fill);
                                ui.painter().set(under, shape);
                                // Once per tab picked, so the wheel can still move away from it.
                                let seen = ui.data(|d| d.get_temp::<PathBuf>(seen_id));
                                if seen.as_ref() != Some(&tab.path) {
                                    ui.scroll_to_rect(rect, None);
                                    ui.data_mut(|d| d.insert_temp(seen_id, tab.path.clone()));
                                }
                            }
                            ui.separator();
                        }
                    });
                });
            let wider = strip.content_size.x > strip.inner_rect.width() + 0.5;
            if wider != overflow {
                ui.data_mut(|d| d.insert_temp(overflow_id, wider));
                ui.ctx().request_repaint();
            }
            if !overflow {
                return;
            }
            let button = icon_button(ui, icon::CHEVRON_DOWN, t("Open tabs"), None)
                .on_hover_text(t("Open tabs"));
            egui::Popup::menu(&button).show(|ui| {
                for tab in &self.wb.tabs {
                    let is_active = active.as_ref() == Some(&tab.path);
                    let open = match &tab.parked {
                        _ if is_active => self.wb.open.as_ref(),
                        Some(p) => Some(&p.open),
                        None => None,
                    };
                    let picked = ui.horizontal(|ui| {
                        // The method's column, so the names line up as in the sidebar.
                        let m = open.map_or("", |o| o.draft.method.as_str());
                        method_badge(ui, m, 4);
                        let clicked = selectable_label(ui, is_active, self.wb.name_of(&tab.path));
                        if open.is_some_and(Open::dirty) {
                            dot(ui, ORANGE);
                        }
                        clicked.clicked()
                    });
                    if picked.inner {
                        listed = Some(tab.path.clone());
                    }
                }
            });
        });
        if let Some(path) = listed {
            // Brought into view even when it's the one already picked.
            ui.data_mut(|d| d.remove::<PathBuf>(seen_id));
            show = Some(path);
        }
        if let Some((i, action)) = menu {
            let paths = self.wb.tabs.iter().map(|t| t.path.clone());
            let paths: Vec<PathBuf> = match action {
                Menu::Duplicate => return self.wb.duplicate(&self.wb.tabs[i].path.clone()),
                Menu::Reopen => return self.wb.reopen_tab(),
                Menu::Others => paths
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, p)| p)
                    .collect(),
                Menu::Right => paths.skip(i + 1).collect(),
                Menu::All => paths.collect(),
            };
            self.wb.close_tabs(paths);
        } else if let Some(path) = close {
            self.wb.close_tab(&path);
        } else if let Some(path) = show {
            self.wb.activate(path, false);
        } else if show_runner {
            (
                self.wb.runner_shown,
                self.wb.capture_shown,
                self.wb.folder_shown,
            ) = (true, false, false);
        } else if close_runner {
            self.wb.close_runner();
        } else if show_capture {
            (
                self.wb.capture_shown,
                self.wb.runner_shown,
                self.wb.folder_shown,
            ) = (true, false, false);
        } else if let Some(i) = show_folder {
            // The tree follows, as it does to a request tab clicked: F2 renames this one.
            self.wb.tree_folder = Some(self.wb.folders[i].dir.clone());
            self.wb.folder_at = i;
            (
                self.wb.folder_shown,
                self.wb.runner_shown,
                self.wb.capture_shown,
            ) = (true, false, false);
        } else if let Some(i) = close_folder {
            self.wb.close_folder_page(i);
        } else if close_capture {
            self.wb.restore_system_proxy();
            (self.wb.capture, self.wb.capture_shown) = (None, false);
        }
    }

    fn main_area(&mut self, ui: &mut egui::Ui) {
        let capture = self.wb.capture_shown || self.wb.capture.is_some();
        let folder = !self.wb.folders.is_empty();
        // As the title bar the row is always there: it's what the window is moved by.
        let title_bar = self.title_bar(ui.ctx());
        if !self.wb.tabs.is_empty()
            || self.wb.runner.is_some()
            || capture
            || folder
            || !self.sidebar_shown()
            || title_bar
        {
            let height = if title_bar {
                crate::appearance::TITLE_BAR
            } else {
                0.0
            };
            egui::Panel::top("tabs").min_size(height).show(ui, |ui| {
                if title_bar {
                    // Before the tabs, so they are in front of it.
                    title_bar_drag(ui, ui.max_rect());
                }
                if self.sidebar_shown() {
                    return self.tab_bar(ui);
                }
                if title_bar {
                    // The traffic lights are over this corner without a sidebar under them.
                    return ui
                        .horizontal_centered(|ui| {
                            ui.add_space(crate::appearance::TRAFFIC_LIGHTS);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    self.env_combo(ui);
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| self.tab_bar(ui),
                                    );
                                },
                            );
                        })
                        .inner;
                }
                // With the sidebar hidden, the environment would be out of sight and reach.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.env_combo(ui);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        self.tab_bar(ui)
                    });
                });
            });
        }
        if self.wb.capture_shown {
            self.capture_ui(ui);
            return;
        }
        if self.wb.runner.is_some() && self.wb.runner_shown {
            self.runner_ui(ui);
            return;
        }
        if self.wb.folder_shown && self.wb.folder_editor().is_some() {
            self.folder_page(ui);
            return;
        }
        let all_vars = self.wb.all_vars();
        let Some(open) = &mut self.wb.open else {
            ui.centered_and_justified(|ui| {
                let key = shortcut_label(ui.ctx(), &NEW_REQUEST);
                ui.weak(tf(
                    "Select a request on the left, or press {} for a new one.",
                    &[&key],
                ))
            });
            return;
        };
        let (mut send, mut save, mut cancel) = (false, false, false);
        let (mut toggle_load, mut start_load) = (false, false);
        let (mut download, mut save_as) = (false, false);
        let (mut start_repeat, mut stop_repeat) = (false, false);
        let repeating = (self.wb.repeat.as_ref())
            .filter(|r| r.path == open.path)
            .map(|r| r.every.as_secs());
        let mut define: Option<Vec<String>> = None;
        let mut fetch_schema = false;
        let mut change_defaults = false;
        let explorer_flags = (self.wb.explorer.replace, self.wb.explorer.blank);
        let mut reflect = false;
        let mut example = None;
        let pending = self.wb.pending.iter().find(|p| p.path == open.path);
        // The folders above the request, outermost first, for the breadcrumb.
        let root = self.wb.ws.collections();
        let crumbs: Vec<(String, PathBuf)> = (open.path.ancestors().skip(1))
            .take_while(|d| d.starts_with(&root) && *d != root)
            .map(|d| (leaf_name(d), d.to_path_buf()))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let mut folder_clicked: Option<PathBuf> = None;
        // An environment's (`Some(None)`: the globals') settings asked for.
        let mut env_clicked: Option<Option<String>> = None;
        // Opened on its Auth tab: asked for from an inherited auth.
        let mut folder_auth = false;
        let mut rename = false;
        // Before `streaming`: whether a gRPC method streams comes from its proto.
        let grpc_source = (open.draft.method == "GRPC").then(|| {
            let url = open.draft.resolved(&all_vars).0.url;
            let imports = &open.draft.settings.import_paths;
            crate::grpc::source(&open.draft.proto, &url, imports)
        });
        if let Some(source) = &grpc_source
            && (self.wb.grpc_methods.as_ref()).is_none_or(|(p, _)| p != source)
        {
            let methods = crate::grpc::methods(source);
            self.wb.grpc_methods = Some((source.clone(), methods));
        }
        let streaming = streams(&open.draft, &self.wb.grpc_methods);
        let session = self.wb.stream.as_mut().filter(|s| s.path == open.path);
        let live = session.as_ref().is_some_and(|s| s.live);
        let half_close = session
            .as_ref()
            .is_some_and(|s| s.grpc.is_some() && s.outgoing.is_some());

        // As in Postman: beside both the request and its response, so edits show live.
        let mut lang_changed = false;
        let mut save_file = false;
        let mut open_external = false;
        let wrap_before = self.wb.wrap_response;
        let filters_before = self.wb.recent_filters.first().cloned();
        let mut raw_changed = false;
        if self.wb.code {
            let panel = egui::Panel::right("code")
                .resizable(true)
                .default_size(380.0)
                .max_size((ui.available_width() - MAIN_LEAST).max(SIDE_LEAST));
            held(ui, "code", panel, |ui| {
                let (wire, _) = open.draft.resolved(&all_vars);
                // code_lang is the last pick; each kind of request shows its nearest.
                let target = crate::codegen::pick(&wire.method, &self.wb.code_lang);
                let targets = crate::codegen::targets(&wire.method);
                let code = crate::codegen::generate(target, wire);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    combo("code_lang").selected_text(target).show_ui(ui, |ui| {
                        for name in targets {
                            if selectable_label(ui, name == target, name).clicked() {
                                lang_changed |= self.wb.code_lang != name;
                                self.wb.code_lang = name.to_owned();
                            }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, icon::X, t("Close"), None)
                            .on_hover_text(t("Close"))
                            .clicked()
                        {
                            self.wb.code = false;
                        }
                        if let Ok(code) = &code
                            && ui.add(primary(t("Copy"))).clicked()
                        {
                            ui.ctx().copy_text(code.clone());
                            self.wb.status = tf("Copied {} snippet", &[&target]);
                        }
                    });
                });
                ui.weak(t("Variables are filled in; scripts don't run."));
                ui.separator();
                match code {
                    Ok(code) if code.len() > crate::varedit::MAX_EDIT => {
                        ui.weak(tf("This snippet is {}: too big to show here. Copy still copies all of it.", &[&human_size(code.len())]));
                    }
                    Ok(code) => {
                        let lang = crate::workbench::syntax::of_target(target);
                        let mut colored = crate::syntax::layouter(lang);
                        // Unwrapped, scrolled sideways: wrapping at the panel's edge
                        // broke URLs and tokens in two.
                        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _| {
                            colored(ui, buf, f32::INFINITY)
                        };
                        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut code.as_str())
                                    .code_editor()
                                    .layouter(&mut layouter)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    }
                    Err(e) => {
                        ui.colored_label(ORANGE, e);
                    }
                }
            });
        }

        // Too narrow for two columns of URL bar and JSON: stacked whatever the toggle says,
        // like yaak and insomnia; widening the window puts it back.
        self.narrow = ui.available_width() < NARROW;
        let beside = self.wb.side_by_side && !self.narrow;
        // Folded where it was: a bar a button tall under the request, a strip a button wide
        // at its right; the request gets the rest, the central panel's margins around it.
        let folded = button_height(ui) + 2.0 * 8.0 + 1.0;
        // Separate ids, so each layout keeps its own dragged size.
        let (id, panel) = if self.wb.hide_response && beside {
            let rest = (ui.available_width() - folded).max(0.0);
            let id = "request-full-side";
            (id, egui::Panel::left(id).exact_size(rest).resizable(false))
        } else if self.wb.hide_response {
            let rest = (ui.available_height() - folded).max(0.0);
            let id = "request-full";
            (id, egui::Panel::top(id).exact_size(rest).resizable(false))
        } else if beside {
            let id = "request-side";
            let panel = egui::Panel::left(id)
                .default_size(ui.available_width() / 2.0)
                .max_size(ui.available_width() - MAIN_LEAST)
                .resizable(true);
            (id, panel)
        } else {
            // Most of the height to the request: a response under 320 px of request took
            // the rest, more than a status and a few lines of body need to be read.
            // And no more than leaves the response its least: under a request sized in a
            // taller window there was none.
            // With a size of its own for a stream one writes to: held to that least in a
            // short window, the request stayed as small under every tab opened after it.
            let (id, least) = match streaming && composes(&open.draft, &self.wb.grpc_methods) {
                true => ("request-composing", STREAM_LEAST),
                false => ("request", RESPONSE_LEAST),
            };
            let panel = egui::Panel::top(id)
                .default_size(ui.available_height() * 0.6)
                .max_size(ui.available_height() - least)
                .resizable(true);
            (id, panel)
        };
        held(ui, id, panel, |ui| {
            ui.add_space(4.0);
            // Buttons first, from the right; the name gets what is left and truncates,
            // instead of running under them.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Right to left: this lands to the right of Save.
                    let more = icon_button(ui, icon::CHEVRON_DOWN, t("More save options"), None)
                        .on_hover_text(t("More save options"));
                    egui::Popup::menu(&more)
                        .id(egui::Id::new("save-more"))
                        .show(|ui| {
                            let key = shortcut_label(ui.ctx(), &SAVE_AS);
                            save_as = (ui.add(egui::Button::new(t("Save as…")).shortcut_text(key)))
                                .on_hover_text(t(
                                    "Save these edits as a new request; this one stays as saved",
                                ))
                                .clicked();
                        });
                    save = ui
                        .add_enabled(open.dirty(), icon_text(ui, icon::SAVE, t("Save")))
                        .on_hover_text(shortcut_label(ui.ctx(), &SAVE))
                        .clicked();
                    if !streaming {
                        let on = self.wb.load.is_some();
                        toggle_load = icon_button(ui, icon::GAUGE, t("Load test"), Some(on))
                            .on_hover_text(t("Load test: many virtual users sending this request"))
                            .clicked();
                    }
                    let on = self.wb.cookie_manager;
                    if icon_button(ui, icon::COOKIE, t("Cookies"), Some(on))
                        .on_hover_text(t("Cookies the server set, sent back automatically"))
                        .clicked()
                    {
                        self.wb.cookie_manager = !on;
                    }
                    let on = self.wb.code;
                    let hint = t("This request as curl, Python, Go, … to copy");
                    let key = shortcut_label(ui.ctx(), &CODE);
                    if icon_button(ui, icon::CODE, t("Code"), Some(on))
                        .on_hover_text(format!("{hint} ({key})"))
                        .clicked()
                    {
                        self.wb.code = !on;
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        // Sideways only: the row is a button tall, and a name in a taller
                        // font (CJK) lost its lower half to it.
                        let (mut clip, max) = (ui.clip_rect(), ui.max_rect());
                        (clip.min.x, clip.max.x) =
                            (clip.min.x.max(max.min.x), clip.max.x.min(max.max.x));
                        ui.set_clip_rect(clip);
                        for (i, (name, dir)) in crumbs.iter().enumerate() {
                            let link = ui.link(RichText::new(name).weak());
                            // The outermost is the collection.
                            let hover = match i {
                                0 => t("Collection settings"),
                                _ => t("Folder settings"),
                            };
                            if link.on_hover_text(hover).clicked() {
                                folder_clicked = Some(dir.clone());
                            }
                            ui.weak("›");
                        }
                        if open.dirty() {
                            dot(ui, ORANGE).on_hover_text(t("Unsaved changes"));
                        }
                        let name = RichText::new(open.name()).strong();
                        let label = egui::Label::new(name)
                            .truncate()
                            .sense(egui::Sense::click());
                        let hover = format!("{}\n{}", open.name(), t("Double-click to rename"));
                        rename = ui.add(label).on_hover_text(hover).double_clicked();
                    });
                });
            });
            ui.horizontal(|ui| {
                method_picker(ui, &mut open.draft.method, pending.is_some() || live);
                // GRAPHQL is a POST whose body is always a query, and the one way to send
                // one: a switch either way carries the query over, as the JSON that goes out.
                let gql = open.draft.method == "GRAPHQL";
                if gql != matches!(open.draft.body, Body::GraphQL { .. }) {
                    let body = std::mem::take(&mut open.draft.body);
                    // Not to a stream or gRPC: the query's JSON went out as a handshake
                    // body, an auth payload or a request message nobody wrote.
                    let http =
                        !model::is_streaming(&open.draft.method) && open.draft.method != "GRPC";
                    open.draft.body = match gql || http {
                        true => body.graphql_switched(gql),
                        false => Body::None,
                    };
                    if gql {
                        self.wb.req_tab = ReqTab::Body;
                    }
                }
                let button = [80.0, 22.0];
                // gRPC answers aren't read as an HTTP body, so they can't go to a file.
                let downloadable = !streaming && open.draft.method != "GRPC";
                let more = match downloadable {
                    // The caret's own width, its icon and padding: the 22 kept for it was
                    // short of that, so the row ran past its pane, and a pane takes the
                    // width of its widest row: what came under it was cut off at the right.
                    true => more_width(ui).max(22.0) + ui.spacing().item_spacing.x,
                    false => 0.0,
                };
                let width = ui.available_width() - button[0] - 8.0 - more;
                let hint = match open.draft.method.as_str() {
                    "MQTT" => "mqtt://{{broker}}:1883",
                    "NATS" => "nats://{{server}}:4222",
                    "SOCKETIO" => "http://{{host}}:3000/namespace",
                    "WS" => "wss://{{host}}/socket",
                    // The server only: the method comes from the picker.
                    "GRPC" => "http://{{host}}:50051",
                    _ => "https://{{host}}/path",
                };
                let url = var_edit(
                    ui,
                    egui::Id::new("url"),
                    &mut open.draft.url,
                    &all_vars,
                    egui::TextStyle::Monospace,
                    false,
                    Some(Lang::Url),
                    Complete::None,
                    |e| e.hint_text(hint).desired_width(width),
                );
                let fills = open.draft.url.contains("{{") || !open.draft.path_vars.is_empty();
                let url = if fills && !url.has_focus() {
                    url.on_hover_ui(|ui| {
                        let wire = open.draft.resolved(&all_vars).0.url;
                        ui.label(RichText::new(clip(&wire, 400)).monospace());
                    })
                } else {
                    url
                };
                if url.changed() {
                    match crate::workbench::editor::url_edited(&mut open.draft) {
                        Some(Ok(said)) => self.wb.status = said,
                        Some(Err(e)) => (self.wb.status, self.wb.failed) = (e.clone(), e),
                        None => {}
                    }
                }
                if url.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    send = true;
                }
                if half_close {
                    cancel = ui
                        .add_sized(button, egui::Button::new(t("End stream")))
                        .on_hover_text(t("Stop sending; the server can still reply"))
                        .clicked();
                } else if pending.is_some() || live {
                    let label = if live { t("Disconnect") } else { t("Cancel") };
                    cancel = ui.add_sized(button, egui::Button::new(label)).clicked();
                } else if let Some(every) = repeating {
                    stop_repeat = (ui.add_sized(button, egui::Button::new(t("Stop repeat"))))
                        .on_hover_text(tf("Sending every {} s", &[&every]))
                        .clicked();
                } else {
                    let label = RichText::new(if streaming { t("Connect") } else { t("Send") })
                        .strong()
                        .color(Color32::WHITE);
                    // A call needs its method: Send only failed with `Method "" should look
                    // like package.Service/Method`.
                    let ready = open.draft.method != "GRPC" || !open.draft.rpc.trim().is_empty();
                    let key = shortcut_label(ui.ctx(), &SEND);
                    send |= (ui.add_enabled_ui(ready, |ui| {
                        let fill = Color32::from_rgb(40, 110, 200);
                        // Connect has no picture that says it; Send's is the paper plane.
                        let button_ = match streaming {
                            true => egui::Button::new(label),
                            false => {
                                let plane = (icon::SEND.image(ui.ctx(), icon_size(ui)))
                                    .tint(Color32::WHITE);
                                egui::Button::new((plane, label))
                            }
                        };
                        ui.add_sized(button, button_.fill(fill))
                    }))
                    .inner
                    .on_hover_text(key)
                    .on_disabled_hover_text(t("Pick a method first (↻ asks the server for them)"))
                    .clicked();
                }
                if downloadable {
                    // As tall as Send beside it.
                    let caret =
                        egui::Button::new(icon::CHEVRON_DOWN.image(ui.ctx(), icon_size(ui)))
                            .image_tint_follows_text_color(true)
                            .min_size(egui::vec2(22.0, 22.0));
                    let button = ui.add_enabled(pending.is_none(), caret);
                    let button = named(button, t("More send options"), None);
                    egui::Popup::menu(&button)
                        .id(egui::Id::new("send-more"))
                        .show(|ui| {
                            let key = shortcut_label(ui.ctx(), &SEND_DOWNLOAD);
                            let button = egui::Button::new(t("Send and download…"));
                            download = (ui.add(button.shortcut_text(key)))
                                .on_hover_text(t(
                                    "Save the response straight to a file, for big ones",
                                ))
                                .clicked();
                            ui.horizontal(|ui| {
                                start_repeat = (ui.button(t("Repeat every")))
                                    .on_hover_text(t(
                                        "Send now and again at this interval, until stopped",
                                    ))
                                    .clicked();
                                let secs = egui::DragValue::new(&mut self.wb.repeat_secs);
                                ui.add(secs.range(1..=3600).suffix(" s"));
                            });
                        });
                }
            });
            if let Some(source) = &grpc_source {
                let (error, ask) = grpc_bar(ui, &mut open.draft, source, &mut self.wb.grpc_methods);
                if let Some(e) = error {
                    (self.wb.status, self.wb.failed) = (e.clone(), e);
                }
                reflect |= ask;
            }
            let (_, mut missing) = open.draft.resolved(&all_vars);
            // `{{?name}}` is asked for on Send, not missing.
            missing.retain(|n| !n.starts_with('?'));
            // A pre-request script may define them; only warn when nothing could.
            let scripted = !open.draft.pre_request.trim().is_empty()
                || !open.draft.inherited.pre_request.is_empty();
            if scripted {
                missing.clear();
            }
            // Without an environment, Globals is where a value works right away.
            let target = self.wb.active_env.as_deref().unwrap_or(t("Globals"));
            ui.add_space(2.0);
            // Wraps: a narrow pane cut the last tabs off.
            ui.horizontal_wrapped(|ui| {
                let count =
                    |kv: &[KeyValue]| kv.iter().filter(|p| p.enabled && !p.key.is_empty()).count();
                let tab = |n: usize, name: &str| {
                    if n > 0 {
                        format!("{name} ({n})")
                    } else {
                        name.to_owned()
                    }
                };
                let current = &mut self.wb.req_tab;
                let d = &open.draft;
                let (method, kinds) = (d.method.as_str(), ReqTab::of(&d.method));
                let examples = d.examples.len();
                if !kinds.contains(current) && !(*current == ReqTab::Examples && examples > 0) {
                    *current = kinds[0];
                }
                let shown = kinds
                    .iter()
                    .chain((examples > 0).then_some(&ReqTab::Examples));
                for &kind in shown {
                    let (label, set) = match kind {
                        ReqTab::Params => (
                            tab(count(&d.params) + count(&d.path_vars), t("Params")),
                            false,
                        ),
                        // gRPC's name for them, as in Postman: they go out as metadata.
                        ReqTab::Headers => {
                            let name = if method == "GRPC" {
                                t("Metadata")
                            } else {
                                t("Headers")
                            };
                            (tab(count(&d.headers), name), false)
                        }
                        ReqTab::Body => {
                            let name = match method {
                                "GRAPHQL" => t("Query"),
                                "GRPC" => t("Message"),
                                "SOCKETIO" => t("Auth payload"),
                                _ => t("Body"),
                            };
                            (name.to_owned(), method != "GRAPHQL" && !d.body.is_empty())
                        }
                        ReqTab::Auth => {
                            let auth = d.effective_auth();
                            (
                                t("Auth").to_owned(),
                                !matches!(auth, Auth::None | Auth::Inherit),
                            )
                        }
                        ReqTab::Scripts => {
                            let set =
                                !d.pre_request.trim().is_empty() || !d.tests.trim().is_empty();
                            (t("Scripts").to_owned(), set)
                        }
                        ReqTab::Vars => (tab(count(&d.response_vars), t("Vars")), false),
                        ReqTab::Asserts => (tab(count(&d.asserts), t("Asserts")), false),
                        // How the request connects, whatever its kind; MQTT and Socket.IO
                        // add their own protocol's settings.
                        ReqTab::Settings => {
                            let default = d.settings.is_default()
                                && match method {
                                    "MQTT" => d.mqtt.with_default_connection() == d.mqtt,
                                    "NATS" => d.nats.with_default_connection() == d.nats,
                                    "SOCKETIO" => d.socketio.is_default(),
                                    _ => true,
                                };
                            (t("Settings").to_owned(), !default)
                        }
                        ReqTab::Docs => (t("Docs").to_owned(), !d.description.trim().is_empty()),
                        ReqTab::Topics => {
                            let topics = d.mqtt.topics.iter();
                            let on = topics.filter(|t| t.enabled && !t.filter.is_empty()).count();
                            (tab(on, t("Topics")), false)
                        }
                        ReqTab::Properties => {
                            let m = &d.mqtt;
                            let extras = [
                                !m.content_type.trim().is_empty(),
                                !m.response_topic.trim().is_empty(),
                                m.expiry_secs > 0,
                            ];
                            let n = count(&m.user_properties)
                                + extras.into_iter().filter(|&set| set).count();
                            (tab(n, t("Properties")), false)
                        }
                        ReqTab::Subjects => {
                            let subjects = d.nats.subjects.iter();
                            let on = subjects
                                .filter(|s| s.enabled && !s.subject.is_empty())
                                .count();
                            (tab(on, t("Subjects")), false)
                        }
                        ReqTab::Kv => (t("Key-value").to_owned(), !d.nats.bucket.is_empty()),
                        ReqTab::Examples => (tab(examples, t("Examples")), false),
                    };
                    sub_tab(ui, current, kind, label, set);
                }
                // After the tabs: on a row of its own it came and went while `{{…}}` was
                // typed, moving the editor below under the pointer.
                if !missing.is_empty() {
                    ui.add_space(12.0);
                    ui.colored_label(ORANGE, tf("Undefined: {}", &[&missing.join(", ")]));
                    if ui.small_button(tf("Define in {}…", &[&target])).clicked() {
                        define = Some(missing.clone());
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| match self.wb.req_tab {
                    ReqTab::Params => {
                        if kv_table(ui, "params", &mut open.draft.params, &all_vars, true) {
                            open.draft.url_from_params();
                        }
                        let d = &mut open.draft;
                        let mut adopted = d.clone();
                        adopted.adopt_inherited();
                        // The ones that go: adopted after the request's own.
                        let came = &adopted.params[d.params.len().min(adopted.params.len())..];
                        let rows: Vec<_> = (d.inherited.params.iter())
                            .filter(|(_, p)| came.iter().any(|c| c.key == p.key))
                            .collect();
                        if let Some(row) = inherited_rows(ui, &rows) {
                            d.params.push(row);
                            d.url_from_params();
                        }
                        path_vars_table(ui, &mut open.draft.path_vars, &all_vars);
                    }
                    // The message's own, with nothing added or inherited: a folder's HTTP
                    // headers aren't for a broker's subscribers.
                    ReqTab::Headers if open.draft.method == "NATS" => {
                        kv_table(ui, "headers", &mut open.draft.headers, &all_vars, true);
                        ui.add_space(8.0);
                        ui.weak(t("Sent with every message you publish."));
                    }
                    ReqTab::Headers => {
                        kv_table(ui, "headers", &mut open.draft.headers, &all_vars, true);
                        let d = &mut open.draft;
                        let mut adopted = d.clone();
                        adopted.adopt_inherited();
                        let came = &adopted.headers[d.headers.len().min(adopted.headers.len())..];
                        let rows: Vec<_> = (d.inherited.headers.iter())
                            .filter(|(_, h)| came.iter().any(|c| c.key == h.key))
                            .collect();
                        let copy = inherited_rows(ui, &rows);
                        // What an HTTP send adds; a gRPC call goes out its own way.
                        if d.method != "GRPC" {
                            let (wire, _) = d.resolved(&all_vars);
                            let mut auto = http::auto_headers(wire, &d.headers, &self.wb.network);
                            // Listed above, with where they're from.
                            auto.retain(|(k, _, _)| {
                                !came.iter().any(|c| c.key.trim().eq_ignore_ascii_case(k))
                            });
                            change_defaults |= auto_headers_ui(ui, auto);
                        }
                        if let Some(row) = copy {
                            d.headers.push(row);
                        }
                    }
                    ReqTab::Body => {
                        // GRAPHQL requests are always a query; no body type to pick.
                        if open.draft.method == "GRAPHQL"
                            && let Body::GraphQL { query, variables } = &mut open.draft.body
                        {
                            fetch_schema |= graphql_editor(
                                ui,
                                query,
                                variables,
                                &mut open.draft.operation,
                                &all_vars,
                                &mut self.wb.explorer,
                            );
                            return;
                        }
                        if let "GRPC" | "SOCKETIO" = open.draft.method.as_str() {
                            json_body_editor(ui, &mut open.draft.body, &all_vars);
                            if open.draft.method == "SOCKETIO" {
                                ui.add_space(8.0);
                                ui.weak(match open.draft.socketio.v2 {
                                    true => t("v2 has no auth payload: a JSON body isn't sent. Put what the server checks in Params; they go on the handshake's query."),
                                    false => t("A JSON body is sent as the auth payload when joining the namespace."),
                                });
                            }
                            return;
                        }
                        fetch_schema |= body_editor(
                            ui,
                            &mut open.draft.body,
                            &mut open.draft.operation,
                            &mut open.draft.headers,
                            &all_vars,
                            &mut self.wb.explorer,
                            egui::Id::new(("body-stash", &open.path)),
                        );
                    }
                    ReqTab::Auth => {
                        let d = &mut open.draft;
                        let inherited = d.inherited.auth.as_ref();
                        if auth_editor(ui, &mut d.auth, &all_vars, inherited, &d.method, "")
                            && let Some((from, _)) = inherited
                        {
                            match from {
                                Source::Folder(name) => {
                                    folder_clicked = (open.path.ancestors())
                                        .find(|dir| store::folder_name(&root, dir) == *name)
                                        .map(Path::to_path_buf);
                                }
                                Source::Environment(name) => env_clicked = Some(Some(name.clone())),
                                Source::Globals => env_clicked = Some(None),
                            }
                            folder_auth = true;
                        }
                    }
                    ReqTab::Scripts => {
                        let json_response = match self.wb.response.as_ref().map(|s| &s.result) {
                            Some(Ok(view))
                                if (view.head.headers.iter()).any(|(k, v)| {
                                    k.eq_ignore_ascii_case("content-type") && v.contains("json")
                                }) =>
                            {
                                Some(view.raw())
                            }
                            _ => None,
                        };
                        scripts_editor(
                            ui,
                            &mut self.wb.script_tab,
                            &mut open.draft.pre_request,
                            &mut open.draft.tests,
                            &open.draft.inherited,
                            json_response,
                            "",
                        )
                    }
                    ReqTab::Vars => {
                        let vars = &mut open.draft.response_vars;
                        kv_table(ui, "response-vars", vars, &all_vars, false);
                        ui.add_space(8.0);
                        ui.weak(t(VARS_HINT));
                    }
                    ReqTab::Asserts => {
                        kv_table(ui, "asserts", &mut open.draft.asserts, &all_vars, false);
                        ui.add_space(8.0);
                        ui.weak(t(ASSERTS_HINT));
                    }
                    ReqTab::Settings => {
                        let (d, timeout) = (&mut open.draft, self.wb.network.timeout_secs);
                        let (s, above) = (&mut d.settings, &d.inherited);
                        match d.method.as_str() {
                            "MQTT" => mqtt_settings(ui, &mut d.mqtt, s, above, timeout),
                            "NATS" => nats_settings(ui, &mut d.nats, s, above, timeout),
                            "SOCKETIO" => socketio_settings(ui, &mut d.socketio, s, above, timeout),
                            method => settings_editor(ui, s, above, method, timeout),
                        }
                    }
                    ReqTab::Topics => {
                        if topics_editor(ui, &mut open.draft.mqtt.topics, live)
                            && let Some(s) = session.as_deref()
                        {
                            s.resubscribe(&open.draft, &all_vars);
                        }
                    }
                    ReqTab::Subjects => {
                        let (done, list) = subjects_editor(ui, &mut open.draft.nats.subjects, live);
                        if let Some(s) = session.as_deref() {
                            if done {
                                s.resubscribe(&open.draft, &all_vars);
                            }
                            if list {
                                s.nats(crate::nats::Command::Streams);
                            }
                        }
                    }
                    ReqTab::Kv => {
                        let r = |s: &str| model::resolve(s, &all_vars, &mut Vec::new());
                        if let Some(op) = kv_editor(ui, &mut open.draft.nats, live, &r)
                            && let Some(s) = session.as_deref()
                        {
                            let bucket = r(open.draft.nats.bucket.trim());
                            s.nats(crate::nats::Command::Kv { bucket, op });
                        }
                    }
                    ReqTab::Properties => {
                        let m = &mut open.draft.mqtt;
                        // Greyed on 3.1.1, with the way out first: editable, they failed
                        // only on Publish, in the status bar.
                        if !m.v5 {
                            ui.horizontal(|ui| {
                                ui.colored_label(ORANGE, t("Message properties need MQTT 5.0."));
                                if ui.small_button(t("Use MQTT 5.0")).clicked() {
                                    m.v5 = true;
                                }
                            });
                            ui.add_space(4.0);
                        }
                        ui.add_enabled_ui(m.v5, |ui| {
                            publish_properties(ui, m);
                            ui.add_space(8.0);
                            kv_table(
                                ui,
                                "mqtt-properties",
                                &mut m.user_properties,
                                &all_vars,
                                true,
                            );
                        });
                        if m.v5 {
                            ui.add_space(8.0);
                            ui.weak(t("Sent with every message you publish."));
                        }
                    }
                    ReqTab::Examples => examples_editor(ui, &mut open.draft.examples),
                    ReqTab::Docs => docs_editor(ui, &mut open.draft.description),
                });
        });

        // ponytail: read from SQLite every frame (an indexed query for at most
        // MAX_RESPONSES rows); cache it per request if it ever shows up in a profile.
        let mut past = Past {
            list: self.wb.ws.responses(&open.path),
            pick: None,
            delete: None,
            clear: false,
        };
        let mut fold = None;
        egui::CentralPanel::default().show(ui, |ui| {
            let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[5].0);
            if self.wb.hide_response && beside {
                ui.vertical_centered(|ui| {
                    if icon_button(ui, icon::CHEVRON_LEFT, t("Show the response"), None)
                        .on_hover_text(format!("{} ({key})", t("Show the response")))
                        .clicked()
                    {
                        fold = Some(false);
                    }
                    // The status code alone: the strip has no room for the rest of the line.
                    match (&pending, &self.wb.response) {
                        (Some(_), _) => {
                            icon_label(ui, icon::HOURGLASS, None);
                        }
                        (None, Some(shown)) if !streaming && self.wb.load.is_none() => {
                            match &shown.result {
                                Ok(view) => {
                                    let s = view.head.status;
                                    let code = RichText::new(s.to_string()).strong();
                                    ui.label(code.color(status_color(s)))
                                        .on_hover_text(t(status_meaning(s)));
                                }
                                Err(e) => {
                                    icon_label(ui, icon::WARNING, Some(RED))
                                        .on_hover_text(e.as_str());
                                }
                            }
                        }
                        _ => {}
                    }
                });
                return;
            }
            if self.wb.hide_response {
                ui.horizontal(|ui| {
                    if icon_button(ui, icon::CHEVRON_UP, t("Show the response"), None)
                        .on_hover_text(format!("{} ({key})", t("Show the response")))
                        .clicked()
                    {
                        fold = Some(false);
                    }
                    // What came back, so a Send needn't unfold it to be seen.
                    match (&pending, &self.wb.response) {
                        (Some(_), _) => {
                            ui.weak(t("Sending…"));
                        }
                        (None, Some(shown)) if !streaming && self.wb.load.is_none() => {
                            match &shown.result {
                                Ok(view) => status_line(ui, view),
                                Err(_) => {
                                    ui.colored_label(RED, t("Request failed"));
                                }
                            }
                        }
                        _ => {
                            ui.weak(t("Response"));
                        }
                    }
                });
                return;
            }
            if let Some(p) = pending {
                // No spinner: it draws every frame, and on a software renderer (WARP on
                // the VDI) each frame is CPU. A count of seconds needs one a second.
                ui.horizontal(|ui| {
                    icon_label(ui, icon::HOURGLASS, None);
                    ui.label(tf("Sending… {} s", &[&format!("{:.0}", p.started.elapsed().as_secs_f32())]));
                });
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                return;
            }
            if let Some(view) = self.wb.load.as_mut() {
                (start_load, toggle_load) = load_ui(ui, view);
                return;
            }
            if streaming {
                let sends = composes(&open.draft, &self.wb.grpc_methods);
                let compose = &mut self.wb.compose;
                match session {
                    Some(s) => stream_ui(ui, s, compose, sends, &mut open.draft, &all_vars),
                    None => {
                        ui.weak(match open.draft.method.as_str() {
                            "MQTT" => t("Press Connect to reach the broker; it subscribes to the topics in the Topics tab. Scripts don't run for MQTT."),
                            "NATS" => t("Press Connect to reach the server; it subscribes to the subjects in the Subjects tab. Scripts don't run for NATS."),
                            "GRPC" => t("Press Connect to start the call. The body is the first message (for a client stream, an array is several, empty is none). Scripts don't run for streams."),
                            "SOCKETIO" => t("Press Connect to join the namespace, then send events: a name, then its argument. Scripts don't run for Socket.IO."),
                            "GRAPHQL" => t("A subscription: press Connect to start it; each event shows here. Scripts don't run for subscriptions."),
                            _ => t("Press Connect to open the stream. Scripts don't run for WebSocket/SSE."),
                        });
                        // Ready to type into before connecting, Send greyed until then.
                        if sends {
                            composer(ui, compose, &mut open.draft, false);
                        }
                    }
                }
                return;
            }
            match &mut self.wb.response {
                None => {
                    ui.horizontal(|ui| {
                        ui.weak(tf("Press Send or {} to see the response.", &[&shortcut_label(ui.ctx(), &SEND)]));
                        past_menu(ui, &mut past, None);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if fold_button(ui, &key, beside) {
                                fold = Some(true);
                            }
                        });
                    });
                    shortcut_list(ui, false);
                }
                Some(shown) => {
                    let pretty_before = shown.result.as_ref().ok().map(|v| v.pretty);
                    let wrap = &mut self.wb.wrap_response;
                    let tab = &mut self.wb.resp_tab;
                    let recent = &mut self.wb.recent_filters;
                    let hide = &mut false;
                    let status = &mut self.wb.status;
                    example = response_ui(ui, shown, tab, wrap, &mut save_file, &mut open_external, &mut past, recent, hide, beside, status);
                    if *hide {
                        fold = Some(true);
                    }
                    if let Ok(view) = &shown.result
                        && pretty_before != Some(view.pretty)
                    {
                        let media = media_type(&view.head);
                        self.wb.raw_types.retain(|t| *t != media);
                        if !view.pretty {
                            self.wb.raw_types.push(media);
                        }
                        raw_changed = true;
                    }
                }
            }
        });
        if let Some(hide) = fold {
            self.wb.hide_response = hide;
            self.wb.save_state();
        }
        let path = self.wb.open.as_ref().map(|o| o.path.clone());
        if past.clear
            && let Some(path) = &path
        {
            match self.wb.ws.clear_responses(path) {
                Ok(()) => {
                    self.wb.statuses.remove(path);
                    self.wb.status = t("Cleared this request's response history").into();
                }
                Err(e) => self.wb.fail(e),
            }
        }
        if let Some(id) = past.delete {
            match self.wb.ws.delete_response(id) {
                Ok(()) => {
                    // Still on screen, but no longer one History can bring back.
                    if let Some(shown) = self.wb.response.as_mut().filter(|s| s.past == Some(id)) {
                        shown.past = None;
                    }
                }
                Err(e) => self.wb.fail(e),
            }
        }
        if let Some(id) = past.pick {
            match self.wb.ws.load_response(id) {
                // Tests and console output aren't kept: the response is what's looked back at.
                Ok(r) => {
                    self.wb.response = Some(Shown {
                        result: Ok(shown_view(r, &self.wb.raw_types)),
                        tests: Vec::new(),
                        logs: Vec::new(),
                        past: Some(id),
                    })
                }
                Err(e) => self.wb.fail(tf("Reading that response: {}", &[&e])),
            }
        }
        if let Some(example) = example {
            self.wb.save_example(example);
        }
        if lang_changed
            || wrap_before != self.wb.wrap_response
            || filters_before != self.wb.recent_filters.first().cloned()
            || raw_changed
        {
            self.wb.save_state();
        }
        if save_file {
            self.wb.ask_save_body();
        }
        if open_external {
            self.wb.open_external();
        }

        if save {
            self.wb.save();
        }
        if cancel || stop_repeat {
            self.wb.repeat = None;
        }
        if cancel {
            if live {
                self.wb.disconnect()
            } else {
                self.wb.cancel()
            }
        }
        if start_repeat && let Some(open) = &self.wb.open {
            self.wb.repeat = Some(Repeat {
                path: open.path.clone(),
                every: Duration::from_secs(self.wb.repeat_secs),
                next: Instant::now(),
            });
        }
        if send {
            self.wb.send(&repaint(ui.ctx()), None);
        }
        if download {
            self.wb.ask_download();
        }
        if save_as {
            self.wb.ask_save_as();
        }
        if reflect {
            self.wb.reflect(&repaint(ui.ctx()));
        }
        if fetch_schema {
            self.wb.fetch_schema(&repaint(ui.ctx()));
        }
        if change_defaults {
            (self.wb.settings, self.wb.settings_tab) = (true, SettingsTab::Network);
        }
        if (self.wb.explorer.replace, self.wb.explorer.blank) != explorer_flags {
            self.wb.save_state();
        }
        if let Some(names) = define {
            self.open_env_editor(self.wb.active_env.clone(), &names);
        }
        if toggle_load {
            self.wb.load = match self.wb.load.take() {
                Some(_) => None,
                None => Some(LoadView {
                    vus: 10,
                    secs: 30,
                    stats: None,
                    abort: None,
                }),
            };
        }
        if start_load {
            self.wb.start_load(&repaint(ui.ctx()));
        }
        if let Some(dir) = folder_clicked {
            self.wb.reveal = Some(dir.clone());
            self.wb.open_folder_editor(dir.clone());
            if folder_auth
                && let Some(ed) = self.wb.folders.get_mut(self.wb.folder_at)
                && ed.dir == dir
            {
                ed.tab = FolderTab::Auth;
            }
        }
        if let Some(env) = env_clicked {
            self.open_env_editor(env, &[]);
            if folder_auth && let Some(ed) = &mut self.wb.env_editor {
                // Not the Variables tab's blank row: it isn't drawn on this one.
                (ed.tab, self.focus_request) = (FolderTab::Auth, None);
            }
        }
        if rename && let Some(open) = &self.wb.open {
            let path = open.path.clone();
            self.wb.dialog = Some(Dialog::name(NameKind::Rename(path), open.name()));
        }
    }

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        let history_len = self.wb.history.len();
        let cookie_count = match &self.wb.dialog {
            Some(Dialog::Confirm(Doomed::Cookies)) => self.wb.cookies.rows().len(),
            _ => 0,
        };
        let folders = self.wb.name_folders();
        let Some(dialog) = &mut self.wb.dialog else {
            return;
        };
        let open_name = self.wb.open.as_ref().map(Open::name).unwrap_or_default();
        let root = self.wb.ws.root.display().to_string();
        let collections = self.wb.ws.collections();
        let names = |p: &Path| (self.wb.names.get(p).cloned()).unwrap_or_else(|| leaf_name(p));
        let mut cancel = false;
        let mut then: Option<Then> = None;
        let targets = match dialog {
            Dialog::Switch { .. } => {
                switch_targets(&self.wb.tree, &self.wb.ws.collections(), &self.wb.envs)
            }
            _ => Vec::new(),
        };
        let tabs: Vec<&PathBuf> = self.wb.tabs.iter().map(|t| &t.path).collect();
        // One id per kind of dialog: shared, the next dialog inherited the last one's
        // remembered sizes (the shortcut list opened 160 px tall after Import).
        let id = egui::Id::new(("dialog", std::mem::discriminant(dialog)));
        let mut modal = egui::Modal::new(id);
        if let Dialog::Switch { .. } = dialog {
            // Pinned to the top: centred, it would jump as the list grows and shrinks.
            let area = egui::Modal::default_area(id).anchor(egui::Align2::CENTER_TOP, [0.0, 80.0]);
            modal = modal.area(area);
        }
        // Room for the list's two columns side by side, as on the pane; one column where
        // the window hasn't that.
        let wide = ctx.content_rect().width() - 2.0 * DIALOG_MARGIN >= SHORTCUTS_WIDE;
        let width = match dialog {
            Dialog::Shortcuts if wide => SHORTCUTS_WIDE,
            // A pasted spec is long lines: the box was 360 px.
            Dialog::Paste { .. } => 560.0,
            _ => 360.0,
        };
        let modal = fitted(ctx, modal, |ui| {
            ui.set_width(dialog_width(ui, width));
            match dialog {
                Dialog::Name { kind, name, error } => {
                    ui.heading(kind.title(&collections));
                    if let NameKind::NewVar { value, secret, .. } = kind {
                        ui.label(RichText::new(clip(value, 120)).monospace().weak());
                        ui.checkbox(secret, t("Secret")).on_hover_text(t(
                            "Kept on this machine only (in apitool.db), never written to the files. \
                     Overrides shared values; values set by scripts land here.",
                        ));
                    }
                    // Labels before their fields: the folder's came after its combo, and the
                    // name had only a hint, gone once typed in.
                    let id = egui::Id::new("name-edit");
                    egui::Grid::new("name-fields")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            if let Some(folder) = kind.folder_mut() {
                                let shown = (folders.iter())
                                    .find(|(_, p)| p == folder)
                                    .map_or("", |(label, _)| label.as_str());
                                ui.label(t("Folder"));
                                combo("name-folder")
                                    .selected_text(shown)
                                    .width(280.0)
                                    .show_ui(ui, |ui| {
                                        for (label, path) in &folders {
                                            selectable_value(ui, folder, path.clone(), label);
                                        }
                                    });
                                ui.end_row();
                            }
                            ui.label(t("Name"));
                            ui.add(
                                egui::TextEdit::singleline(name)
                                    .id(id)
                                    .desired_width(f32::INFINITY),
                            );
                            ui.end_row();
                        });
                    // Before refocusing: Enter is what made the field let go of focus.
                    let enter = enter_pressed(ui);
                    if !enter && ui.memory(|m| m.focused().is_none()) {
                        // Whole name selected, as a file manager renames: the cursor was
                        // wherever the last rename left it.
                        focus_all(ui.ctx(), id, name);
                    }
                    if !error.is_empty() {
                        ui.colored_label(RED, error.as_str());
                    }
                    let verb = kind.verb();
                    ui.horizontal(|ui| {
                        if ui.add(primary(verb)).clicked() || enter {
                            then = Some(Box::new(|app, _| app.submit_name()));
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Delete(paths) => {
                    ui.heading(t("Delete"));
                    let what = match paths.as_slice() {
                        [path] if !crate::store::is_request(path) => tf(
                            "Delete the folder \"{}\" and everything in it?",
                            &[&leaf_name(path)],
                        ),
                        [path] => tf("Delete the request \"{}\"?", &[&names(path)]),
                        _ if paths.iter().all(|p| crate::store::is_request(p)) => {
                            tf("Delete these {} requests?", &[&paths.len()])
                        }
                        _ => tf(
                            "Delete these {} items, folders with everything in them?",
                            &[&paths.len()],
                        ),
                    };
                    ui.label(what);
                    if paths.len() > 1 {
                        const SHOWN: usize = 8;
                        for path in paths.iter().take(SHOWN) {
                            let slash = if crate::store::is_request(path) {
                                ""
                            } else {
                                "/"
                            };
                            ui.weak(format!("• {}{slash}", names(path)));
                        }
                        if paths.len() > SHOWN {
                            ui.weak(tf("… and {} more", &[&(paths.len() - SHOWN)]));
                        }
                    }
                    ui.horizontal(|ui| {
                        let delete = egui::Button::new(
                            RichText::new(t("Delete")).strong().color(Color32::WHITE),
                        )
                        .fill(RED);
                        if ui.add(delete).clicked() || enter_pressed(ui) {
                            let paths = outermost(paths);
                            then = Some(Box::new(move |app, _| {
                                app.wb.dialog = None;
                                let mut deleted = Vec::new();
                                for path in paths {
                                    match app.wb.ws.delete(&path) {
                                        Ok(()) => deleted.push(path),
                                        Err(e) => app.wb.fail(e),
                                    }
                                }
                                // The delete was confirmed; its tabs close without asking.
                                let active = app.wb.open.as_ref().map(|o| o.path.clone());
                                let gone = |p: &Path| deleted.iter().any(|d| p.starts_with(d));
                                app.wb
                                    .tabs
                                    .retain(|t| !gone(&t.path) || Some(&t.path) == active.as_ref());
                                if let Some(i) = active
                                    .filter(|p| gone(p))
                                    .and_then(|p| app.wb.tab_index(&p))
                                {
                                    app.wb.drop_tab(i);
                                }
                                app.wb.tree_picked.clear();
                                if app.wb.tree_folder.as_deref().is_some_and(gone) {
                                    app.wb.tree_folder = None;
                                }
                                app.wb.save_state();
                                app.wb.reload();
                            }));
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Confirm(doomed) => {
                    // The button says what it does, apart from the one under the dialog
                    // that opened it.
                    let (title, text, go) = match doomed {
                        Doomed::History => (
                            t("Clear history"),
                            tf(
                                "Delete all {} requests in History? This can't be undone.",
                                &[&history_len],
                            ),
                            t("Clear history").to_owned(),
                        ),
                        Doomed::Env(name) => (
                            t("Delete environment"),
                            tf(
                                "Delete the environment \"{}\", its secret values too? This can't be undone.",
                                &[name],
                            ),
                            tf("Delete {}", &[name]),
                        ),
                        Doomed::Cookies => (
                            t("Clear all cookies"),
                            tf(
                                "Delete all {} cookies? The logins they hold end; this can't be undone.",
                                &[&cookie_count],
                            ),
                            t("Delete all cookies").to_owned(),
                        ),
                        Doomed::Ca => (
                            t("Make a new CA"),
                            t("Every app that trusts the current CA stops connecting through the capture until it trusts the new one. Make a new one?").to_owned(),
                            t("Replace the CA").to_owned(),
                        ),
                    };
                    ui.heading(title);
                    ui.label(text);
                    ui.horizontal(|ui| {
                        let go =
                            egui::Button::new(RichText::new(go).strong().color(Color32::WHITE))
                                .fill(RED);
                        if ui.add(go).clicked() || enter_pressed(ui) {
                            let doomed = doomed.clone();
                            then = Some(Box::new(move |app, _| {
                                app.wb.dialog = None;
                                app.wb.confirmed(doomed);
                            }));
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Unsaved(_) => {
                    ui.heading(t("Unsaved changes"));
                    ui.label(tf("Save changes to \"{}\"?", &[&open_name]));
                    ui.horizontal(|ui| {
                        let save = ui.add(primary(t("Save"))).clicked() || enter_pressed(ui);
                        let discard = ui.button(t("Discard")).clicked();
                        cancel = ui.button(t("Cancel")).clicked();
                        if save || discard {
                            then = Some(Box::new(move |app, _| app.wb.answer_unsaved(save)));
                        }
                    });
                }
                Dialog::SaveBody {
                    path,
                    error,
                    download,
                } => {
                    ui.heading(match download {
                        true => t("Send and download"),
                        false => t("Save response body"),
                    });
                    if *download {
                        ui.weak(t(
                            "A successful response goes straight to this file, however big.",
                        ));
                    }
                    let edit = ui
                        .horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                browse(ui, path, &[], true);
                                ui.add(
                                    egui::TextEdit::singleline(path)
                                        .hint_text(t("File path"))
                                        .desired_width(f32::INFINITY),
                                )
                            })
                            .inner
                        })
                        .inner;
                    let enter = enter_pressed(ui);
                    if !enter && ui.memory(|m| m.focused().is_none()) {
                        edit.request_focus();
                    }
                    if !error.is_empty() {
                        ui.colored_label(RED, error.as_str());
                    }
                    ui.horizontal(|ui| {
                        let label = if *download { t("Send") } else { t("Save") };
                        if ui.add(primary(label)).clicked() || enter {
                            then = Some(Box::new(|app, ctx| app.wb.save_body(&repaint(ctx))));
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Prompt { values, .. } => {
                    ui.heading(t("Values for this request"));
                    let mut enter = false;
                    egui::Grid::new("prompts").num_columns(2).show(ui, |ui| {
                        for (i, (name, value)) in values.iter_mut().enumerate() {
                            ui.label(name.trim_start_matches('?'));
                            let edit =
                                ui.add(egui::TextEdit::singleline(value).desired_width(240.0));
                            enter |= enter_pressed(ui);
                            if i == 0 && !enter && ui.memory(|m| m.focused().is_none()) {
                                edit.request_focus();
                            }
                            ui.end_row();
                        }
                    });
                    ui.weak(t(
                        "Asked by {{?name}}; kept until apitool closes, never saved.",
                    ));
                    ui.horizontal(|ui| {
                        if ui.add(primary(t("Send"))).clicked() || enter {
                            then = Some(Box::new(|app, ctx| {
                                let Some(Dialog::Prompt { values, download }) =
                                    app.wb.dialog.take()
                                else {
                                    return;
                                };
                                app.wb.prompted.extend(values.iter().cloned());
                                app.wb.answers = Some(values.into_iter().collect());
                                app.wb.send(&repaint(ctx), download);
                            }));
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Switch { query, selected } => {
                    // Taken before the field sees them: they'd move its cursor.
                    ui.input_mut(|i| {
                        if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                            *selected += 1;
                        }
                        if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                            *selected = selected.saturating_sub(1);
                        }
                    });
                    let edit = ui.add(
                        egui::TextEdit::singleline(query)
                            .hint_text(t("Go to a request, folder, environment or action"))
                            .desired_width(f32::INFINITY),
                    );
                    let enter = enter_pressed(ui);
                    if !enter && ui.memory(|m| m.focused().is_none()) {
                        edit.request_focus();
                    }
                    let typed = query.trim().to_lowercase();
                    // Nothing typed: the open tabs, environments and actions, as VS Code's
                    // and Postman's lists start. The 12 shortest labels were arbitrary.
                    let mut hits: Vec<_> = (targets.iter())
                        .filter_map(|t| {
                            if typed.is_empty() {
                                let at: (usize, usize) = match &t.2 {
                                    Go::Request(p) => (0, tabs.iter().position(|q| *q == p)?),
                                    Go::Env(_) => (1, 0),
                                    Go::Action(_) => (2, 0),
                                    Go::Folder(_) => return None,
                                };
                                return Some(((false, at.0, at.1), t, false));
                            }
                            // A URL only holding what's typed: scattered letters are in most
                            // of them.
                            let url = (!typed.is_empty())
                                .then(|| t.3.to_lowercase().find(&typed))
                                .flatten()
                                .map(|at| (false, at, t.3.len()));
                            let rank = fuzzy(&t.0, query).into_iter().chain(url).min()?;
                            Some((rank, t, url.is_some()))
                        })
                        .collect();
                    hits.sort_by_key(|(rank, ..)| *rank);
                    hits.truncate(12);
                    *selected = (*selected).min(hits.len().saturating_sub(1));
                    let mut go = None;
                    for (i, (_, (label, badge, target, url), by_url)) in hits.iter().enumerate() {
                        let row = ui.horizontal(|ui| {
                            match target {
                                Go::Request(_) => {
                                    method_badge(ui, badge, 7);
                                }
                                Go::Folder(_) | Go::Env(_) | Go::Action(_) => {
                                    let text = RichText::new(format!("{badge:<7}"));
                                    ui.label(text.monospace().small().weak());
                                }
                            }
                            let button = selectable(ui, i == *selected, label.as_str());
                            let button = ui.add(button);
                            // What it was found by.
                            if *by_url {
                                let url = RichText::new(url).small().weak();
                                ui.add(egui::Label::new(url).truncate().selectable(false));
                            }
                            button
                        });
                        if row.inner.clicked() || (enter && i == *selected) {
                            go = Some(target.clone());
                        }
                    }
                    if hits.is_empty() {
                        ui.weak(t("Nothing matches."));
                    }
                    if let Some(go) = go {
                        then = Some(Box::new(move |app, _| {
                            app.wb.dialog = None;
                            match go {
                                Go::Request(path) => {
                                    app.wb.reveal = Some(path.clone());
                                    app.wb.activate(path, true);
                                }
                                Go::Folder(dir) => {
                                    app.wb.reveal = Some(dir.clone());
                                    app.wb.open_folder_editor(dir);
                                }
                                Go::Env(name) => app.wb.set_env(Some(name)),
                                Go::Action(action) => app.act(action),
                            }
                        }));
                    }
                }
                Dialog::Sync => {
                    ui.heading(t("Workspace files changed"));
                    ui.label(tf(
                        "The files in {} changed outside apitool (a git pull?), and so did \
                         this workspace since they were last in step. Which one should stay? \
                         The other one's changes are lost, unless git has them.",
                        &[&root],
                    ));
                    ui.horizontal(|ui| {
                        for (label, use_files) in [
                            (t("Use the files"), true),
                            (t("Keep this workspace"), false),
                        ] {
                            if ui.button(label).clicked() {
                                then = Some(Box::new(move |app, _| {
                                    app.wb.dialog = None;
                                    match app.wb.ws.resolve(use_files) {
                                        Ok(()) => app.wb.refresh_from_disk(),
                                        Err(e) => app
                                            .wb
                                            .fail(tf("Workspace files not in step: {}", &[&e])),
                                    }
                                }));
                            }
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::RemoteConflict(paths) => {
                    ui.heading(t("Changed in both places"));
                    ui.label(tf(
                        "Since the last sync, these changed both in {} and here. Which should \
                         stay? The other side's changes to them are lost.",
                        &[&self.wb.remote.path()],
                    ));
                    const SHOWN: usize = 8;
                    for path in paths.iter().take(SHOWN) {
                        let name = path.strip_prefix("collections/").unwrap_or(path);
                        ui.monospace(name.strip_suffix(".toml").unwrap_or(name));
                    }
                    if paths.len() > SHOWN {
                        ui.weak(tf("… and {} more", &[&(paths.len() - SHOWN)]));
                    }
                    ui.horizontal(|ui| {
                        use crate::sync::Resolution;
                        for (label, resolution) in [
                            (t("Use the repository's"), Resolution::UseRemote),
                            (t("Keep this machine's"), Resolution::KeepLocal),
                        ] {
                            if ui.button(label).clicked() {
                                then = Some(Box::new(move |app, ctx| {
                                    app.wb.dialog = None;
                                    app.wb.start_sync(&repaint(ctx), Some(resolution));
                                }));
                            }
                        }
                        cancel = ui.button(t("Cancel")).clicked();
                    });
                }
                Dialog::Paste { text, note } => {
                    ui.heading(t("Import a collection or spec"));
                    ui.label(t(
                        "A Postman collection, environment or globals (v2.1, or a v3 folder), \
                         an OpenAPI 3 / Swagger 2 spec, an Insomnia v4/v5 export or a HAR from \
                         the browser's devtools: choose the file or folder, paste it or its \
                         path, or drop it here. Nothing already here is replaced. A curl \
                         command goes into the URL bar instead.",
                    ));
                    // An exported collection is often past MAX_EDIT once pasted.
                    let id = egui::Id::new("postman-text");
                    let edit = match crate::varedit::too_big(ui, id, text) {
                        Some(note) => note,
                        None => {
                            egui::ScrollArea::vertical()
                                .max_height(160.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(text)
                                            .id(id)
                                            .hint_text(t("JSON, YAML or a path"))
                                            .code_editor()
                                            .desired_rows(4)
                                            .desired_width(f32::INFINITY),
                                    )
                                })
                                .inner
                        }
                    };
                    // Ready for Ctrl+V.
                    if ui.memory(|m| m.focused().is_none()) {
                        edit.request_focus();
                    }
                    if !note.is_empty() {
                        ui.colored_label(ORANGE, note.as_str());
                    }
                    let dropped = ui.input(|i| {
                        let file = i.raw.dropped_files.first();
                        file.map(|f| f.path().display().to_string())
                    });
                    ui.horizontal(|ui| {
                        let typed = !text.trim().is_empty();
                        let import = ui.add_enabled(typed, primary(t("Import"))).clicked();
                        let chosen = icon_button(ui, icon::FILE_INPUT, t("Choose file…"), None)
                            .on_hover_text(t("Pick the exported file instead of pasting it"))
                            .clicked()
                            .then(|| {
                                let kinds: &[&str] = &["json", "yaml", "yml", "har"];
                                pick_file("", &[(t("Collection, spec or HAR"), kinds)], false)
                            })
                            .flatten();
                        let folder = icon_button(ui, icon::FOLDER_INPUT, t("Choose folder…"), None)
                            .on_hover_text(t(
                                "A Postman v3 collection folder, or a Native Git workspace \
                                 with its environments and globals",
                            ))
                            .clicked()
                            .then(|| rfd::FileDialog::new().pick_folder())
                            .flatten()
                            .map(|p| p.display().to_string());
                        let input =
                            (dropped.or(chosen).or(folder)).or(import.then(|| text.clone()));
                        if let Some(input) = input {
                            then = Some(Box::new(move |app, _| app.wb.submit_import(&input)));
                        }
                        cancel = ui.button(t("Close")).clicked();
                    });
                }
                Dialog::Shortcuts => {
                    ui.heading(t("Keyboard shortcuts"));
                    shortcut_list(ui, true);
                    cancel = ui.button(t("Close")).clicked();
                }
            }
        });
        if cancel || modal.should_close() {
            self.wb.dialog = None;
        }
        if let Some(f) = then {
            f(self, ctx);
        }
    }

    fn env_editor_ui(&mut self, ctx: &egui::Context) {
        let Some(ed) = &mut self.wb.env_editor else {
            return;
        };
        let (mut save, mut delete, mut close, mut duplicate) = (false, false, false, false);
        // Under the delete question: its Escape is that dialog's. And a field's while one
        // was being typed in: Escape leaves the field (or a script's find box) first. As of
        // the last frame: egui lets go of the focus on Escape before anything is drawn.
        let typing = egui::Id::new("env-editor-typing");
        let was_typing = ctx.data(|d| d.get_temp(typing)).unwrap_or(false);
        let asking = self.wb.dialog.is_some() || was_typing;
        let file =
            (ed.env.as_ref()).map_or("globals.toml".into(), |n| format!("environments/{n}.toml"));
        // Only explicit buttons close this one: a stray click outside must not drop edits.
        // Hung from the top, not centred: a tab shorter than the last moved the whole
        // window, its tabs out from under the pointer. (A fixed height instead kept the
        // fields from taking a click.)
        let id = egui::Id::new("env-editor");
        let area = egui::Modal::default_area(id).anchor(egui::Align2::CENTER_TOP, [0.0, 60.0]);
        fitted(ctx, egui::Modal::new(id).area(area), |ui| {
            ui.set_width(dialog_width(ui, 620.0));
            match &ed.env {
                Some(name) => ui.heading(tf("Environment: {}", &[&name])),
                None => ui.heading(t("Globals")),
            };
            if ed.env.is_none() {
                ui.weak(t("Available in every environment; an environment or folder variable with the same name wins."));
            }
            ui.horizontal(|ui| {
                let n = (ed.shared.iter().chain(&ed.secret))
                    .filter(|v| v.enabled && !v.key.is_empty())
                    .count();
                sub_tab(
                    ui,
                    &mut ed.tab,
                    FolderTab::Vars,
                    counted(n, t("Variables")),
                    false,
                );
                scope_tabs(ui, &mut ed.tab, &ed.scope);
            });
            ui.separator();
            // No further down than leaves the buttons under it inside the window: the
            // dialog hangs from the top, and only its buttons close it.
            let under = 70.0;
            let room = ui.ctx().content_rect().bottom() - ui.cursor().top() - under;
            let scroll = egui::ScrollArea::vertical().max_height(room.clamp(80.0, 420.0));
            scroll.show(ui, |ui| {
                // What `{{…}}` is in this environment, not in the active one: a value made of
                // another variable is red only when that one is nowhere.
                let mut vars = self.wb.globals.clone();
                let own = (ed.shared.iter().chain(&ed.secret)).filter(|v| v.enabled);
                vars.extend(own.map(|v| (v.key.clone(), v.value.clone())));
                let vars = &vars;
                if ed.tab != FolderTab::Vars {
                    let (scope, parent, tab) = (&mut ed.scope, &ed.parent, ed.tab);
                    let script_tab = &mut self.wb.script_tab;
                    let timeout = self.wb.network.timeout_secs;
                    return scope_editor(ui, "env", tab, scope, parent, vars, script_tab, timeout);
                }
                ui.label(RichText::new(t("Shared")).strong());
                ui.weak(tf(
                    "Written to {} in the workspace folder, for git.",
                    &[&file],
                ));
                kv_table(ui, "env-shared", &mut ed.shared, vars, false);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Secret")).strong());
                    secrets_eye(ui, true);
                });
                ui.weak(t(
                    "Kept on this machine only (in apitool.db), never written to the files. \
                     Overrides shared values; values set by scripts land here.",
                ));
                kv_table(ui, "env-secret", &mut ed.secret, vars, false);
            });
            if !ed.error.is_empty() {
                ui.colored_label(RED, ed.error.as_str());
            }
            ui.separator();
            ui.horizontal(|ui| {
                save = ui
                    .add(primary(t("Save")))
                    .on_hover_text(shortcut_label(ui.ctx(), &SAVE))
                    .clicked()
                    || enter_pressed(ui);
                if ed.env.is_some() {
                    duplicate = icon_button(ui, icon::COPY_PLUS, t("Duplicate…"), None)
                        .on_hover_text(t(
                            "Save, then copy into a new environment (e.g. dev → prod)",
                        ))
                        .clicked();
                    // As shown, edits included; for Postman's Import > Raw text.
                    let postman = t("Copy as Postman environment");
                    if icon_button(ui, icon::COPY, postman, None)
                        .on_hover_text(postman)
                        .clicked()
                    {
                        let name = ed.env.as_deref().unwrap_or_default();
                        let json = crate::postman::environment_json(name, &ed.shared, &ed.secret);
                        ui.ctx().copy_text(json);
                        self.wb.status = tf("Copied {} as a Postman environment", &[&name]);
                    }
                }
                // After the actions, as in every dialog; deleting stays apart at the right.
                let close_label = if ed.confirm_discard {
                    RichText::new(t("Discard changes")).color(RED)
                } else {
                    RichText::new(t("Close"))
                };
                close = ui.button(close_label).clicked() || (!asking && escape_pressed(ui));
                if ed.env.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = RichText::new(t("Delete environment")).color(RED);
                        delete = ui.button(label).clicked();
                    });
                }
            });
        });
        let typing_now = ctx.text_edit_focused();
        ctx.data_mut(|d| d.insert_temp(typing, typing_now));
        if save || duplicate {
            let from = ed.env.clone();
            if self.wb.save_env_editor()
                && duplicate
                && let Some(from) = from
            {
                let name = format!("{from} copy");
                self.wb.dialog = Some(Dialog::name(NameKind::DuplicateEnv(from), name));
            }
        } else if delete && let Some(name) = ed.env.clone() {
            self.wb.dialog = Some(Dialog::Confirm(Doomed::Env(name)));
        } else if close {
            if ed.dirty() && !ed.confirm_discard {
                ed.confirm_discard = true;
            } else {
                self.wb.env_editor = None;
            }
        }
    }

    /// The folder page, in the main area: what every request in the folder shares.
    fn folder_page(&mut self, ui: &mut egui::Ui) {
        let collections = self.wb.ws.collections();
        let Some(ed) = self.wb.folders.get_mut(self.wb.folder_at) else {
            return;
        };
        let (mut save, mut discard) = (false, false);
        let mut vars = self.wb.globals.clone();
        vars.extend(self.wb.vars.clone());
        vars.extend(ed.parent.vars.clone());
        let own = ed.folder.vars.iter().filter(|v| v.enabled);
        vars.extend(own.map(|v| (v.key.clone(), v.value.clone())));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let collection = ed.dir.parent() == Some(&collections);
            if collection {
                icon_label(ui, icon::LAYERS, Some(ui.visuals().weak_text_color()));
            }
            ui.heading(match collection {
                true => tf("Collection: {}", &[&ed.name]),
                false => tf("Folder: {}", &[&ed.name]),
            });
        });
        ui.weak(t(
            "Shared by every request in this folder and its subfolders. \
             Written to its .folder.toml, for git.",
        ));
        // Wrapped, as a request's tabs are: seven in a line are wider than a narrow pane.
        ui.horizontal_wrapped(|ui| {
            let f = &ed.folder;
            let n = (f.vars.iter())
                .filter(|v| v.enabled && !v.key.is_empty())
                .count();
            sub_tab(
                ui,
                &mut ed.tab,
                FolderTab::Vars,
                counted(n, t("Variables")),
                false,
            );
            scope_tabs(ui, &mut ed.tab, &f.scope);
            let docs = !f.description.trim().is_empty();
            sub_tab(ui, &mut ed.tab, FolderTab::Docs, t("Docs").to_owned(), docs);
        });
        ui.separator();
        egui::Panel::bottom("folder-actions").show(ui, |ui| {
            if !ed.error.is_empty() {
                ui.colored_label(RED, ed.error.as_str());
            }
            ui.horizontal(|ui| {
                let dirty = ed.folder != ed.saved;
                save = ui
                    .add_enabled(dirty, primary(t("Save")))
                    .on_hover_text(shortcut_label(ui.ctx(), &SAVE))
                    .clicked();
                let label = RichText::new(t("Discard changes"));
                let label = if ed.confirm_discard {
                    label.color(RED)
                } else {
                    label
                };
                discard = dirty && ui.button(label).clicked();
            });
        });
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| match ed.tab {
                FolderTab::Vars => {
                    ui.weak(t(
                        "Above environments: a folder variable wins over an environment \
                         variable with the same name, an inner folder's over an outer \
                         one's. Keep secrets in a secret environment.",
                    ));
                    kv_table(ui, "folder-vars", &mut ed.folder.vars, &vars, false);
                }
                FolderTab::Docs => docs_editor(ui, &mut ed.folder.description),
                tab => {
                    let (scope, parent) = (&mut ed.folder.scope, &ed.parent);
                    let script_tab = &mut self.wb.script_tab;
                    let timeout = self.wb.network.timeout_secs;
                    scope_editor(ui, "folder", tab, scope, parent, &vars, script_tab, timeout)
                }
            });
        if save {
            self.wb.save_folder_editor();
        } else if discard && let Some(ed) = self.wb.folders.get_mut(self.wb.folder_at) {
            ed.folder = ed.saved.clone();
            ed.confirm_discard = false;
        }
    }

    fn cookie_manager_ui(&mut self, ctx: &egui::Context) {
        if !self.wb.cookie_manager {
            return;
        }
        let rows = self.wb.cookies.rows();
        let (mut close, mut remove, mut clear) = (false, None, false);
        // A centred modal like every other dialog: as a free window it opened over the
        // environment picker, far from the cookie icon at the right.
        let id = egui::Id::new("cookies");
        let modal = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width(dialog_width(ui, 560.0));
            ui.heading(t("Cookies"));
            if rows.is_empty() {
                ui.weak(t("No cookies yet. Set-Cookie responses fill the jar."));
            } else {
                ui.weak(t(
                    "Sent back to matching URLs, unless a request sets its own Cookie header.",
                ));
                // Only the list scrolls, under its heading and over Close.
                let room = body_room(ui, id).min(400.0);
                // Its scroll bar at the dialog's edge, as Settings', not after the rows.
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height(room)
                    .min_scrolled_height(room)
                    .show(ui, |ui| {
                        let mut domain = "";
                        for (i, r) in rows.iter().enumerate() {
                            if r.domain != domain {
                                ui.strong(&r.domain);
                                domain = &r.domain;
                            }
                            ui.horizontal(|ui| {
                                if icon_button(ui, icon::TRASH, t("Delete"), None)
                                    .on_hover_text(t("Delete"))
                                    .clicked()
                                {
                                    remove = Some(i);
                                }
                                ui.monospace(format!("{}={}", r.name, clip(&r.value, 60)));
                                let expires = r.expires.as_deref().unwrap_or(t("Session"));
                                match r.flags.is_empty() {
                                    true => ui.weak(format!("{} · {expires}", r.path)),
                                    false => {
                                        ui.weak(format!("{} · {expires} · {}", r.path, r.flags))
                                    }
                                };
                            });
                        }
                    });
            }
            let foot = ui.cursor().top();
            ui.separator();
            ui.horizontal(|ui| {
                close = ui.button(t("Close")).clicked();
                // At the right, apart from Close, as Delete environment is.
                let right = egui::Layout::right_to_left(egui::Align::Center);
                if !rows.is_empty() {
                    ui.with_layout(right, |ui| {
                        // Every login at once, with no undo: asked first.
                        clear = ui
                            .button(RichText::new(t("Clear all")).color(RED))
                            .clicked();
                    });
                }
            });
            footer_ends(ui, id, foot);
        });
        if let Some(i) = remove {
            self.wb.cookies.remove(&rows[i]);
            self.wb.save_cookies();
        }
        if clear {
            self.wb.dialog = Some(Dialog::Confirm(Doomed::Cookies));
        }
        if close || modal.should_close() {
            self.wb.cookie_manager = false;
        }
    }

    /// Every variable `{{name}}` can resolve to right now, scope by scope, docked at the
    /// right like Postman's: a value shadowed by a nearer scope is still listed, struck
    /// through, and environment and global values are edited in place.
    fn quick_look_panel(&mut self, ui: &mut egui::Ui) {
        let env = self.wb.active_env.clone();
        let folder =
            (self.wb.open.as_ref()).map_or_else(HashMap::new, |o| o.draft.inherited.vars.clone());
        let env_label = env.clone().unwrap_or_default();
        let mut set: Option<(Option<String>, String, String)> = None;
        let mut edit = None;
        let mut close = false;
        let panel = egui::Panel::right("quick-look")
            .resizable(true)
            .default_size(320.0)
            .max_size((ui.available_width() - MAIN_LEAST).max(SIDE_LEAST));
        held(ui, "quick-look", panel, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.strong(t("Variables in scope"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = icon_button(ui, icon::X, t("Close"), None)
                        .on_hover_text(t("Close"))
                        .clicked();
                    if !self.wb.secrets.is_empty() {
                        secrets_eye(ui, true);
                    }
                });
            });
            ui.weak(t(
                "The nearest scope wins. Enter keeps an edited value, Esc puts it back.",
            ));
            ui.separator();
            let shown = secrets_eye(ui, false);
            let masked = |k: &str| !shown && self.wb.secrets.contains(k);
            let sorted = |vars: &HashMap<String, String>| {
                let mut vars: Vec<(String, String)> =
                    vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                vars.sort_by_key(|(k, _)| k.to_lowercase());
                vars
            };
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    let heading = |ui: &mut egui::Ui, title: String, tip: String| {
                        ui.horizontal(|ui| {
                            ui.strong(title);
                            icon_button(ui, icon::PENCIL, t("Edit"), None)
                                .on_hover_text(tip)
                                .clicked()
                        })
                        .inner
                    };
                    // Nearest first, as they win.
                    if !folder.is_empty() {
                        ui.strong(t("Folders"));
                        ui.weak(t("Set in Folder settings."));
                        egui::Grid::new("qv-folder")
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                for (k, v) in sorted(&folder) {
                                    scope_var(
                                        ui,
                                        egui::Id::new(("qv-folder", &k)),
                                        &k,
                                        &v,
                                        None,
                                        false,
                                        false,
                                    );
                                }
                            });
                        ui.add_space(8.0);
                    }
                    match &env {
                        Some(name) => {
                            if heading(ui, tf("Environment: {}", &[name]), tf("Edit {}", &[name])) {
                                edit = Some(Some(name.clone()));
                            }
                            egui::Grid::new("qv-env")
                                .num_columns(2)
                                .striped(true)
                                .show(ui, |ui| {
                                    for (k, v) in sorted(&self.wb.vars) {
                                        let id = egui::Id::new(("qv-env", &k));
                                        let hide = masked(&k);
                                        let over = folder.contains_key(&k).then_some(t("Folders"));
                                        if let Some(new) =
                                            scope_var(ui, id, &k, &v, over, true, hide)
                                        {
                                            set = Some((env.clone(), k, new));
                                        }
                                    }
                                });
                        }
                        None => {
                            ui.strong(t("No environment"));
                        }
                    }
                    ui.add_space(8.0);
                    if heading(ui, t("Globals").to_owned(), t("Edit Globals").to_owned()) {
                        edit = Some(None);
                    }
                    egui::Grid::new("qv-globals")
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| {
                            for (k, v) in sorted(&self.wb.globals) {
                                let over = if folder.contains_key(&k) {
                                    Some(t("Folders"))
                                } else if self.wb.vars.contains_key(&k) {
                                    Some(env_label.as_str())
                                } else {
                                    None
                                };
                                let id = egui::Id::new(("qv-globals", &k));
                                let hide = masked(&k);
                                if let Some(new) = scope_var(ui, id, &k, &v, over, true, hide) {
                                    set = Some((None, k, new));
                                }
                            }
                        });
                    if self.wb.vars.is_empty() && folder.is_empty() && self.wb.globals.is_empty() {
                        ui.weak(t(
                            "No variables yet. Add some to an environment or to Globals.",
                        ));
                    }
                    ui.add_space(8.0);
                    // 120 names don't fit a line: name the common ones, autocomplete has the rest.
                    ui.weak(tf(
                        "Always available: $guid, $timestamp, $randomInt, $randomEmail… \
                         ({} in all; type {{$ for the list)",
                        &[&model::DYNAMIC.len()],
                    ));
                });
        });
        self.wb.quick_look &= !close;
        if let Some((env, name, value)) = set
            && let Err(e) = self.wb.set_var(env.as_deref(), &name, &value, true)
        {
            self.wb.fail(e);
        }
        if let Some(env) = edit {
            self.open_env_editor(env, &[]);
        }
    }
}

/// A row of the Variables panel. `over` names the scope whose value wins over this one;
/// `edit` false is a value kept elsewhere (a folder's settings). Returns the new value once
/// typed and confirmed: Enter or clicking away keeps it, Esc drops it. `masked` hides a
/// secret's value.
fn scope_var(
    ui: &mut egui::Ui,
    id: egui::Id,
    name: &str,
    value: &str,
    over: Option<&str>,
    edit: bool,
    masked: bool,
) -> Option<String> {
    let label = match over {
        Some(_) => RichText::new(name).monospace().strikethrough().weak(),
        None => RichText::new(name).monospace(),
    };
    let label = ui.label(label);
    if let Some(over) = over {
        label.on_hover_text(tf("Overridden by {}", &[&over]));
    }
    let mut out = None;
    if edit && value.len() <= crate::varedit::MAX_EDIT {
        // The text being typed lives in egui's memory, so a value reloaded meanwhile
        // doesn't overwrite it.
        let typed = id.with("typed");
        let mut text = ui
            .data(|d| d.get_temp::<String>(typed))
            .unwrap_or_else(|| value.to_owned());
        let field = egui::TextEdit::singleline(&mut text)
            .id(id)
            .password(masked)
            .font(egui::TextStyle::Monospace)
            .desired_width(ui.available_width().max(80.0));
        let r = ui.add(field);
        if r.has_focus() {
            ui.data_mut(|d| d.insert_temp(typed, text.clone()));
        }
        if r.lost_focus() {
            ui.data_mut(|d| d.remove::<String>(typed));
            let dropped = ui.input(|i| i.key_pressed(Key::Escape));
            if !dropped && text != value {
                out = Some(text);
            }
        }
    } else if masked {
        ui.label(RichText::new("••••••••").monospace());
    } else {
        ui.label(RichText::new(clip(value, 60)).monospace())
            .on_hover_text(value);
    }
    ui.end_row();
    out
}

impl App {
    /// The active environment, picked from a list.
    fn env_combo(&mut self, ui: &mut egui::Ui) {
        let mut label = RichText::new(
            self.wb
                .active_env
                .clone()
                .unwrap_or_else(|| t("No environment").into()),
        );
        if let Some(color) = self.env_color() {
            label = label.color(color).strong();
        }
        let (mut chosen, mut edit, mut create) = (None, None, false);
        combo("env")
            .selected_text(label)
            .width(150.0)
            .show_ui(ui, |ui| {
                if selectable_label(ui, self.wb.active_env.is_none(), t("No environment")).clicked()
                {
                    chosen = Some(None);
                }
                for name in &self.wb.envs {
                    ui.horizontal(|ui| {
                        // Without switching to it, as in Postman's list: only the active
                        // one had an edit button.
                        let label = tf("Edit {}", &[name]);
                        if icon_button(ui, icon::PENCIL, &label, None)
                            .on_hover_text(&label)
                            .clicked()
                        {
                            edit = Some(name.clone());
                        }
                        if selectable_label(ui, self.wb.active_env.as_ref() == Some(name), name)
                            .clicked()
                        {
                            chosen = Some(Some(name.clone()));
                        }
                    });
                }
                ui.separator();
                // Here, not beside Globals in the sidebar, where its + read as "add a global".
                create = (ui.add(icon_text(ui, icon::PLUS, t("New environment")))).clicked();
            });
        if let Some(env) = chosen {
            self.wb.set_env(env);
        }
        if let Some(name) = edit {
            self.open_env_editor(Some(name), &[]);
        }
        if create {
            self.wb.dialog = Some(Dialog::name(NameKind::NewEnv, ""));
        }
    }

    fn runner_ui(&mut self, ui: &mut egui::Ui) {
        let (mut start, mut close, mut export) = (false, false, None);
        let (mut again, mut toggled) = (false, None);
        let Some(view) = &mut self.wb.runner else {
            return;
        };
        let options = view.options.clone();
        let running = view.run.as_ref().is_some_and(RunState::running);
        // The tree may have changed since the pane opened: new requests join at the end.
        let tree = tree_requests(&self.wb.tree, &view.scope);
        view.order = run_order(&tree, &view.order);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.heading(tf("Run: {}", &[&view.title]));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = icon_button(ui, icon::X, t("Close"), None)
                    .on_hover_text(t("Close"))
                    .clicked();
            });
        });
        ui.add_enabled_ui(!running, |ui| {
            egui::Grid::new("runner-settings").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label(t("Data file"));
                ui.horizontal(|ui| {
                    // And its button beside it: the field took all of a page narrower
                    // than this, the button went past the edge and widened the page, and
                    // the export button at the right of the row below went out with it.
                    let button = button_height(ui) + ui.spacing().item_spacing.x;
                    let room = ui.available_width() - button - FIELD_MARGINS;
                    ui.add(
                        egui::TextEdit::singleline(&mut view.data_path)
                            .hint_text(t("Optional CSV (with header row) or JSON array; one iteration per row"))
                            .desired_width(room.min(480.0)),
                    );
                    browse(ui, &mut view.data_path, &[(t("CSV or JSON"), &["csv", "json"])], false);
                });
                ui.end_row();
                ui.label(t("Iterations"));
                let has_data = !view.data_path.trim().is_empty();
                ui.add_enabled(!has_data, egui::DragValue::new(&mut view.iterations).range(1..=10_000))
                    .on_disabled_hover_text(t("Set by the number of data rows"));
                ui.end_row();
                ui.label(t("Delay"));
                ui.add(egui::DragValue::new(&mut view.delay_ms).range(0..=60_000).suffix(" ms"));
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut view.bail, t("Stop at the first failure"));
                ui.end_row();
                let o = &mut view.options;
                ui.label("");
                ui.checkbox(&mut o.keep_vars, t("Keep variable values")).on_hover_text(t(
                    "Off, what the run sets still carries from request to request, \
                     but the environment and globals stay as they were",
                ));
                ui.end_row();
                ui.label(t("Cookies"));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut o.empty_jar, t("Run without stored cookies"))
                        .on_hover_text(t("Start from an empty cookie jar"));
                    ui.checkbox(&mut o.save_cookies, t("Save cookies after the run"))
                        .on_hover_text(t("Off, the cookie jar is left as it was before the run"));
                });
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut o.save_responses, t("Save responses")).on_hover_text(t(
                    "Keep each response, with up to 32 KiB of its body, to open from the results",
                ));
                ui.end_row();
            });
        });
        if view.options != options {
            let key = self.wb.ws.key(&view.scope);
            match view.options == RunOptions::default() {
                true => self.wb.run_options.remove(&key),
                false => self.wb.run_options.insert(key, view.options.clone()),
            };
        }
        if !view.error.is_empty() {
            ui.colored_label(RED, view.error.as_str());
        }
        ui.horizontal(|ui| {
            if running {
                if ui.button(t("Cancel")).clicked() {
                    let run = view.run.as_mut().expect("running");
                    run.abort.abort();
                    run.finished = Some(run.started.elapsed());
                    self.wb.status =
                        t("Run cancelled; variable changes from it were discarded.").into();
                }
            } else {
                let label = RichText::new(t("Run")).strong().color(Color32::WHITE);
                let play = icon::PLAY
                    .image(ui.ctx(), icon_size(ui))
                    .tint(Color32::WHITE);
                start = ui
                    .add(egui::Button::new((play, label)).fill(Color32::from_rgb(40, 110, 200)))
                    .clicked();
                if view.run.is_some() {
                    again = (ui.add(icon_text(ui, icon::REFRESH, t("Run again"))))
                        .on_hover_text(t(
                            "What these results ran: the same requests in the same order, \
                             with the same settings",
                        ))
                        .clicked();
                }
            }
            ui.checkbox(&mut view.only_failures, t("Failures only"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let done = view
                    .run
                    .as_ref()
                    .is_some_and(|r| !r.running() && !r.items.is_empty());
                let label = t("Export the results as JUnit XML…");
                if ui
                    .add_enabled_ui(done, |ui| icon_button(ui, icon::EXPORT, label, None))
                    .inner
                    .on_hover_text(label)
                    .on_disabled_hover_text(label)
                    .clicked()
                {
                    let xml = [(t("JUnit XML"), &["xml"][..])];
                    export = pick_file("apitool-run.xml", &xml, true);
                }
            });
        });
        ui.separator();

        // No more than half the page: the results are the other.
        let most = (ui.available_width() / 2.0).max(180.0);
        let panel = egui::Panel::left("runner-order")
            .resizable(true)
            .default_size(280.0)
            .size_range(180.0..=most);
        let changed = held(ui, "runner-order", panel, |ui| {
            ui.add_enabled_ui(!running, |ui| {
                run_order_ui(ui, &mut view.order, &tree, &self.wb.ws)
            })
            .inner
        })
        .inner;
        if changed {
            let key = self.wb.ws.key(&view.scope);
            let as_tree = view
                .order
                .iter()
                .map(|(p, _)| p)
                .eq(tree.iter().map(|(p, _)| p));
            match as_tree && view.order.iter().all(|(_, on)| *on) {
                true => self.wb.run_orders.remove(&key),
                false => {
                    let keys = view.order.iter().map(|(p, on)| (self.wb.ws.key(p), *on));
                    self.wb.run_orders.insert(key, keys.collect())
                }
            };
        }

        if let Some(run) = &view.run {
            let (done, failed, (tests_passed, tests_total)) = (run.done, run.failed, run.tests);
            let elapsed = run.finished.unwrap_or_else(|| run.started.elapsed());
            ui.add(
                egui::ProgressBar::new(done as f32 / run.total.max(1) as f32)
                    .text(format!("{done}/{}", run.total)),
            );
            ui.horizontal(|ui| {
                ui.label(format!("{:.1} s", elapsed.as_secs_f32()));
                ui.separator();
                ui.colored_label(
                    if failed == 0 { GREEN } else { RED },
                    match failed {
                        1 => t("1 failed request").to_owned(),
                        n => tf("{} failed requests", &[&n]),
                    },
                );
                ui.separator();
                let color = if tests_passed == tests_total {
                    GREEN
                } else {
                    RED
                };
                ui.colored_label(color, tf("Tests {}/{}", &[&tests_passed, &tests_total]));
                if run.finished.is_some() && done < run.total {
                    ui.separator();
                    // A bailing run ends at its first failure; any other ends early by Cancel.
                    match run.setup.bail && failed > 0 {
                        true => ui.colored_label(ORANGE, t("stopped at the first failure")),
                        false => ui.colored_label(ORANGE, t("cancelled")),
                    };
                }
            });
            if running {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
            ui.separator();
            if done > run.items.len() {
                let shown = run.items.len();
                ui.weak(tf(
                    "Showing {} of {}: failures and the latest passes.",
                    &[&shown, &done],
                ));
            }
            egui::ScrollArea::vertical()
                .id_salt("runner-results")
                .auto_shrink(false)
                .stick_to_bottom(running)
                .show(ui, |ui| {
                    for (i, item) in (run.items.iter().enumerate())
                        .filter(|(_, i)| !view.only_failures || i.failed())
                    {
                        if run_item_ui(ui, item, run.open == Some(i)) {
                            toggled = Some(i);
                        }
                    }
                });
        } else {
            ui.weak(t(
                "The ticked requests run in the order on the left, with the selected environment.",
            ));
        }
        if let Some(i) = toggled
            && let Some(run) = &mut view.run
        {
            run.open = (run.open != Some(i)).then_some(i);
        }

        if close {
            self.wb.close_runner();
        } else if start || again {
            let view = self.wb.runner.as_ref().expect("runner open");
            let setup = match (again, &view.run) {
                (true, Some(run)) => run.setup.clone(),
                _ => view.setup(),
            };
            self.wb.start_run(&repaint(ui.ctx()), setup);
        } else if let Some(path) = export {
            self.wb.export_run(Path::new(&path));
        }
    }

    /// Changes show at once; they're kept when the window closes.
    fn settings_ui(&mut self, ctx: &egui::Context) {
        use crate::appearance::{DEFAULT_SIZE, SIZES, Theme};
        if !self.wb.settings {
            // Closed some other way than its own close: what was typed under Network is dropped.
            self.wb.network_editor = None;
            return;
        }
        // Why the system's script was skipped: what Windows is configured with says nothing
        // about whether it worked.
        let skipped = (self.wb.client.get()).and_then(|c| c.as_ref().ok()?.note.clone());
        let (net_draft, net_now) = (&mut self.wb.network_editor, &self.wb.network);
        let mut apply_net = false;
        let families = self
            .font_families
            .get_or_insert_with(crate::appearance::families);
        let a = &mut self.wb.appearance;
        let log_level = &mut self.wb.log_level;
        let forget_responses = &mut self.wb.forget_responses;
        let mut open_logs = false;
        let (updates, update) = (&mut self.wb.updates, &self.wb.update);
        let (mcp_window, mcp_client) = (&mut self.wb.mcp_window, &mut self.wb.mcp_client);
        let (bind_host, bind_port) = (&mut self.wb.mcp_bind_host, &mut self.wb.mcp_bind_port);
        let mut rebind = false;
        let serving = match &self.wb.mcp {
            Some(Ok(host)) => Some(Ok((host.addr, host.token.clone()))),
            Some(Err(e)) => Some(Err(e.clone())),
            None => None,
        };
        let cli_name = if cfg!(windows) {
            "apitool-cli.exe"
        } else {
            "apitool-cli"
        };
        let cli = std::env::current_exe().map(|exe| exe.with_file_name(cli_name));
        let root = self.wb.ws.root.clone();
        let mut copied = None;
        let (remote, remote_token) = (&mut self.wb.remote, &mut self.wb.remote_token);
        let (token_saved, syncing) = (self.wb.remote_token_saved, self.wb.syncing);
        let remote_passphrase = &mut self.wb.remote_passphrase;
        let passphrase_saved = self.wb.remote_passphrase_saved;
        let mut sync_now = false;
        let mut close = false;
        let (mut check, mut install, mut restart) = (false, None, false);
        let tab = &mut self.wb.settings_tab;
        let id = egui::Id::new("settings");
        let modal = egui::Modal::new(id).show(ctx, |ui| {
            // As wide as Network needs, on every tab: a width per tab moved the tabs.
            ui.set_width(dialog_width(ui, 560.0));
            ui.heading(t("Settings"));
            ui.add_space(6.0);
            // A tab each: in one long grid, the sections ran together and got misread.
            segmented(ui, |ui| {
                sub_tab(ui, tab, SettingsTab::General, t("General"), false);
                sub_tab(ui, tab, SettingsTab::Network, t("Network"), false);
                sub_tab(ui, tab, SettingsTab::Updates, t("Updates"), false);
                sub_tab(ui, tab, SettingsTab::Mcp, "MCP", false).on_hover_text(t(
                    "Model Context Protocol: lets an LLM client such as Claude or Cursor use apitool",
                ));
                sub_tab(ui, tab, SettingsTab::Sync, t("Sync"), false);
            });
            ui.separator();
            // Only the tab scrolls: scrolled with it, the tabs went out of view in a short window.
            let room = body_room(ui, id);
            let scroll = egui::ScrollArea::vertical().auto_shrink([false, true]);
            scroll.max_height(room).min_scrolled_height(room).show(ui, |ui| {
                let top = ui.cursor().top();
                match *tab {
                    SettingsTab::General => {
                        egui::Grid::new("appearance")
                            .num_columns(2)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(t("Language"));
                                ui.horizontal(|ui| {
                                    use crate::i18n::Lang;
                                    selectable_value(ui, &mut a.language, Lang::English, "English");
                                    selectable_value(ui, &mut a.language, Lang::ZhTw, "繁體中文");
                                });
                                ui.end_row();
                                ui.label(t("Theme"));
                                ui.horizontal(|ui| {
                                    for (theme, name) in [
                                        (Theme::System, t("System")),
                                        (Theme::Light, t("Light")),
                                        (Theme::Dark, t("Dark")),
                                    ] {
                                        selectable_value(ui, &mut a.theme, theme, name);
                                    }
                                });
                                ui.end_row();
                                ui.label(t("Interface font"));
                                let all = families.iter().map(|f| &f.0);
                                font_picker(ui, "ui-font", &mut a.ui_font, all);
                                ui.end_row();
                                ui.label(t("Code font"));
                                let mono = families.iter().filter(|f| f.1).map(|f| &f.0);
                                font_picker(ui, "code-font", &mut a.code_font, mono);
                                ui.end_row();
                                ui.label(t("Text size"));
                                ui.horizontal(|ui| {
                                    let slider = egui::Slider::new(&mut a.size, SIZES).step_by(0.5);
                                    ui.add(slider.suffix(" pt"));
                                    if a.size != DEFAULT_SIZE
                                        && icon_button(ui, icon::RESET, t("Reset"), None)
                                            .on_hover_text(t("Reset"))
                                            .clicked()
                                    {
                                        a.size = DEFAULT_SIZE;
                                    }
                                });
                                ui.end_row();
                                ui.label(t("Log"));
                                ui.horizontal(|ui| {
                                    use crate::logfile::Level;
                                    let name = |l| match l {
                                        Level::Error => t("Errors"),
                                        Level::Warn => t("Warnings"),
                                        Level::Info => t("Info"),
                                        Level::Debug => t("Debug"),
                                        Level::Trace => t("Trace"),
                                    };
                                    let before = *log_level;
                                    combo("log-level")
                                        .selected_text(name(*log_level))
                                        .show_ui(ui, |ui| {
                                            for l in Level::ALL {
                                                selectable_value(ui, log_level, l, name(l));
                                            }
                                        })
                                        .response
                                        .on_hover_text(t(
                                            "How much goes into apitool.log. Debug adds each step of a request or stream: proxy picked, connection, TLS, redirects, status. Trace also each message's size. Headers, bodies and tokens are never written, nor a URL's query.",
                                        ));
                                    if *log_level != before {
                                        crate::logfile::set_level(*log_level);
                                    }
                                    if let Some(path) = crate::logfile::path() {
                                        open_logs = icon_button(ui, icon::FOLDER_OPEN, t("Open the log's folder"), None)
                                            .on_hover_text(path.display().to_string())
                                            .clicked();
                                    }
                                });
                                ui.end_row();
                                ui.label(t("Response history"));
                                let mut keep = !*forget_responses;
                                ui.checkbox(&mut keep, t("Keep each request's last 10 responses"))
                                    .on_hover_text(t(
                                        "Each Send keeps its response for the response's History menu (the clock icon). Examples are separate: only Save as example adds one.",
                                    ));
                                *forget_responses = !keep;
                                ui.end_row();
                            });
                    }
                    SettingsTab::Network => {
                        // A copy until Apply: a proxy URL half typed would be used, and a mode
                        // picked on the way to its URL would cut the network off meanwhile.
                        let net = net_draft.get_or_insert_with(|| net_now.clone());
                        network_settings(ui, net, skipped.as_deref());
                    }
                    SettingsTab::Updates => {
                        ui.vertical(|ui| {
                            use crate::update::Check;
                            let label = |c| match c {
                                Check::Never => t("Don't check"),
                                Check::AtStart => t("Check when apitool starts"),
                                Check::Daily => t("Check every day"),
                                Check::Weekly => t("Check every week"),
                            };
                            ui.horizontal(|ui| {
                                ui.label(t("Check for updates"));
                                combo("update-check")
                                    .selected_text(label(updates.check))
                                    .show_ui(ui, |ui| {
                                        for c in
                                            [Check::Never, Check::AtStart, Check::Daily, Check::Weekly]
                                        {
                                            selectable_value(ui, &mut updates.check, c, label(c));
                                        }
                                    });
                                ui.checkbox(&mut updates.install, t("Install automatically"))
                                    .on_hover_text(t(
                                        "Downloads it in the background; it starts next time",
                                    ));
                            });
                            ui.horizontal_wrapped(|ui| {
                                let busy = matches!(update, Update::Checking | Update::Installing(_));
                                check = ui
                                    .add_enabled_ui(!busy, |ui| {
                                        icon_button(ui, icon::REFRESH, t("Check now"), None)
                                            .on_hover_text(t("Check for an update now"))
                                    })
                                    .inner
                                    .clicked();
                                match update {
                                    Update::Idle => {
                                        ui.weak(format!("apitool {}", crate::update::CURRENT));
                                    }
                                    Update::Checking => {
                                        icon_label(ui, icon::HOURGLASS, None);
                                    }
                                    Update::UpToDate => {
                                        ui.label(tf(
                                            "apitool {} is the latest",
                                            &[&crate::update::CURRENT],
                                        ));
                                    }
                                    Update::Available(r) => {
                                        ui.label(tf("{} is available", &[&r.version]));
                                        if r.archive.is_some() && ui.button(t("Install")).clicked() {
                                            install = Some(r.clone());
                                        }
                                        ui.hyperlink_to(t("Release notes"), &r.page);
                                    }
                                    Update::Installing(v) => {
                                        icon_label(ui, icon::HOURGLASS, None);
                                        ui.label(tf("Installing {}…", &[v]));
                                    }
                                    Update::Installed(v) => {
                                        ui.label(tf("{} is installed and starts next time", &[v]));
                                        restart = ui.button(t("Restart now")).clicked();
                                    }
                                    Update::Failed(e) => {
                                        ui.colored_label(ORANGE, clip(e, 200));
                                    }
                                }
                            });
                        });
                    }
                    SettingsTab::Mcp => {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(t("Client"));
                                combo("mcp-client")
                                    .selected_text(MCP_CLIENTS[*mcp_client])
                                    .show_ui(ui, |ui| {
                                        for (i, name) in MCP_CLIENTS.iter().enumerate() {
                                            selectable_value(ui, mcp_client, i, *name);
                                        }
                                    });
                                ui.checkbox(mcp_window, t("Let it operate this window"))
                                    .on_hover_text(t(
                                        "While apitool runs, the client can also see what's open, open requests, press Send and switch environments here. Without it, the client works on the workspace, even with apitool closed.",
                                    ));
                            });
                            if *mcp_window {
                                ui.horizontal(|ui| {
                                    ui.label(t("Host"));
                                    let host = egui::TextEdit::singleline(bind_host)
                                        .hint_text("127.0.0.1")
                                        .desired_width(110.0);
                                    let host = ui.add(host).on_hover_text(t(
                                        "127.0.0.1: this machine only. 0.0.0.0: other machines too; every call still needs the token.",
                                    ));
                                    ui.label(t("Port"));
                                    let auto = t("auto");
                                    // Typed, not dragged: a port is a number to pick, not a slider.
                                    let port = egui::DragValue::new(bind_port)
                                        .speed(0.0)
                                        .custom_formatter(move |n, _| match n as u16 {
                                            0 => auto.to_owned(),
                                            n => n.to_string(),
                                        })
                                        .custom_parser(move |s| match s.trim() {
                                            "" => Some(0.0),
                                            s if s == auto => Some(0.0),
                                            s => s.parse().ok(),
                                        });
                                    let port = ui.add(port).on_hover_text(t(
                                        "auto: a free one the system picks, new each start",
                                    ));
                                    rebind = host.lost_focus() || port.lost_focus();
                                });
                            }
                            if let Ok(cli) = &cli
                                && !cli.exists()
                            {
                                let at = cli.display();
                                ui.colored_label(ORANGE, tf("apitool-cli isn't at {}", &[&at]));
                            }
                            match &serving {
                                Some(Err(e)) => {
                                    ui.colored_label(ORANGE, tf("Can't serve MCP: {}", &[e]));
                                }
                                // Shown without apitool-cli too: a client connecting over HTTP
                                // doesn't need it, only the token it would read for one.
                                Some(Ok((addr, token))) if *mcp_window => {
                                    let url = format!("http://{addr}/mcp");
                                    ui.weak(tf("Serving this window on {}", &[&url]));
                                    ui.horizontal(|ui| {
                                        ui.label(t("Token"));
                                        ui.label(RichText::new(token).monospace()).on_hover_text(t(
                                            "Sent as Authorization: Bearer by a client that connects over HTTP. New each start.",
                                        ));
                                        if icon_button(ui, icon::COPY, t("Copy"), None)
                                            .on_hover_text(t("Copy"))
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(token.clone());
                                            copied = Some(t("Copied the token").to_owned());
                                        }
                                    });
                                }
                                _ => {}
                            }
                            if let Ok(cli) = &cli {
                                let setup = mcp_setup(*mcp_client, cli, &root, *mcp_window);
                                if code_block(ui, &setup) {
                                    ui.ctx().copy_text(setup.clone());
                                    let client = MCP_CLIENTS[*mcp_client];
                                    copied = Some(tf("Copied the setup for {}", &[&client]));
                                }
                                ui.weak(match *mcp_client {
                                    0 => t("Run it in a terminal; add --scope user for every project."),
                                    1 => t("Add it to claude_desktop_config.json (Claude's Settings > Developer > Edit Config), then restart Claude."),
                                    _ => t("Add it to ~/.cursor/mcp.json, or .cursor/mcp.json in a project."),
                                });
                            }
                        });
                    }
                    SettingsTab::Sync => {
                        use crate::sync::Provider;
                        // Labelled rows: hint text alone was gone once a field was filled in.
                        egui::Grid::new("sync-fields").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                            ui.label(t("Service"));
                            combo("remote-provider")
                                .selected_text(remote.provider.name())
                                .show_ui(ui, |ui| {
                                    for p in [Provider::GitHub, Provider::GitLab] {
                                        selectable_value(ui, &mut remote.provider, p, p.name());
                                    }
                                });
                            ui.end_row();
                            ui.label(t("Repository"));
                            ui.horizontal(|ui| {
                                let repo = egui::TextEdit::singleline(&mut remote.repo)
                                    .hint_text(t("owner/repository"))
                                    .desired_width(230.0);
                                ui.add(repo);
                                ui.label(t("Branch"));
                                let branch = egui::TextEdit::singleline(&mut remote.branch)
                                    .hint_text("main")
                                    .desired_width(70.0);
                                ui.add(branch);
                            });
                            ui.end_row();
                            ui.label(t("Token"));
                            ui.horizontal(|ui| {
                                let hint = match token_saved {
                                    true => t("Token kept; type to replace"),
                                    false => t("Personal access token"),
                                };
                                let scope = match remote.provider {
                                    Provider::GitHub => t("A fine-grained token with Contents: read and write on the repository"),
                                    Provider::GitLab => t("A token with the api scope"),
                                };
                                let field = egui::TextEdit::singleline(remote_token)
                                    .password(true)
                                    .hint_text(hint)
                                    .desired_width(230.0);
                                ui.add(field).on_hover_text(scope);
                                ui.hyperlink_to(t("Create a token"), remote.token_page())
                                    .on_hover_text(tf(
                                        "Sign in to {} and make one with what sync needs filled in",
                                        &[&remote.provider.name()],
                                    ));
                            });
                            ui.end_row();
                            ui.label(t("Sync automatically"));
                            let every = |m: u32| match m {
                                0 => t("Off").to_owned(),
                                60 => t("Every hour").to_owned(),
                                m => tf("Every {} minutes", &[&m]),
                            };
                            combo("remote-every")
                                .selected_text(every(remote.every))
                                .show_ui(ui, |ui| {
                                    for m in crate::sync::EVERY {
                                        selectable_value(ui, &mut remote.every, m, every(m));
                                    }
                                })
                                .response
                                .on_hover_text(t("When apitool starts, then this often"));
                            ui.end_row();
                            ui.label(t("Also sync"));
                            ui.horizontal(|ui| {
                                let share = &mut remote.share;
                                ui.checkbox(&mut share.secrets, t("Secret values"));
                                ui.checkbox(&mut share.history, t("History"));
                                ui.checkbox(&mut share.cookies, t("Cookies"));
                                ui.checkbox(&mut share.tokens, t("OAuth tokens"));
                            });
                            ui.end_row();
                            if remote.share.any() {
                                ui.label(t("Passphrase"));
                                let hint = match passphrase_saved {
                                    true => t("Passphrase kept; type to replace"),
                                    false => t("Passphrase, the same on every machine"),
                                };
                                let field = egui::TextEdit::singleline(remote_passphrase)
                                    .password(true)
                                    .hint_text(hint)
                                    .desired_width(230.0);
                                ui.add(field).on_hover_text(t("What's ticked is encrypted with it before it leaves; another machine opens it with the same one."));
                                ui.end_row();
                            }
                            // Greyed with what's missing beside it: greyed alone left a guess.
                            let why = if syncing {
                                Some(t("Syncing…"))
                            } else if !remote.is_set() {
                                Some(t("Fill in the repository and branch first"))
                            } else if !token_saved && remote_token.is_empty() {
                                Some(t("Paste a token first"))
                            } else if remote.share.any() && !passphrase_saved && remote_passphrase.is_empty() {
                                Some(t("Set a passphrase first: what's ticked goes encrypted"))
                            } else {
                                None
                            };
                            ui.label("");
                            ui.horizontal(|ui| {
                                sync_now = (ui.add_enabled_ui(why.is_none(), |ui| {
                                    icon_button(ui, icon::REFRESH, t("Sync now"), None)
                                        .on_hover_text(t("Sync now"))
                                }))
                                .inner
                                .clicked();
                                if let Some(why) = why {
                                    ui.weak(why);
                                }
                            });
                            ui.end_row();
                        });
                        ui.weak(t(
                            "To a private repository. What isn't ticked stays on this machine.",
                        ));
                    }
                }
                // As tall as the tallest tab shown yet: a shorter one would re-centre the window
                // and move the tabs out from under the pointer.
                let (used, tallest) = (ui.cursor().top() - top, egui::Id::new("settings-tallest"));
                let most = ui.data_mut(|d| {
                    let most = d.get_temp_mut_or(tallest, 0.0f32);
                    *most = most.max(used);
                    *most
                });
                ui.add_space(most - used);
            });
            let foot = ui.cursor().top();
            ui.separator();
            // As every dialog's footer: the action, then Close, from the left. By Close:
            // under the default headers it read as theirs.
            ui.horizontal(|ui| {
                if *tab == SettingsTab::Network {
                    let changed = net_draft.as_ref().is_some_and(|n| n != net_now);
                    // Blue only when it would do something.
                    let button = match changed {
                        true => primary(t("Apply")),
                        false => egui::Button::new(t("Apply")),
                    };
                    apply_net = (ui.add_enabled(changed, button))
                        .on_hover_text(t("Close drops what isn't applied"))
                        .clicked()
                        || (changed && enter_pressed(ui));
                }
                close = ui.button(t("Close")).clicked();
            });
            footer_ends(ui, id, foot);
        });
        if let Some(copied) = copied {
            self.wb.status = copied;
        }
        if open_logs
            && let Some(dir) = crate::logfile::path().and_then(|p| p.parent())
            && let Err(e) = crate::auth::open_browser(&dir.display().to_string())
        {
            self.wb.fail(e);
        }
        // Not per keystroke: half a port number would bind somewhere else first.
        if rebind || close || modal.should_close() {
            self.wb.mcp_rebind = true;
        }
        if sync_now || close || modal.should_close() {
            let typed = [
                (
                    crate::store::SYNC_TOKEN,
                    &mut self.wb.remote_token,
                    &mut self.wb.remote_token_saved,
                ),
                (
                    crate::store::SYNC_PASSPHRASE,
                    &mut self.wb.remote_passphrase,
                    &mut self.wb.remote_passphrase_saved,
                ),
            ];
            for (name, value, saved) in typed.into_iter().filter(|(_, v, _)| !v.is_empty()) {
                match self
                    .wb
                    .ws
                    .set_sync_secret(name, std::mem::take(value).trim())
                {
                    Ok(()) => *saved = true,
                    Err(e) => {
                        let e = tf("Sync: {}", &[&e]);
                        (self.wb.status, self.wb.failed) = (e.clone(), e);
                    }
                }
            }
        }
        if sync_now {
            self.wb.save_state();
            self.wb.start_sync(&repaint(ctx), None);
        }
        if close || modal.should_close() {
            self.wb.settings = false;
            // Only Apply applies: a click outside closes too, and took a proxy picked on
            // the way to typing its URL.
            if !apply_net
                && (self.wb.network_editor.as_ref()).is_some_and(|n| *n != self.wb.network)
            {
                self.wb.status = t("Network settings not applied: closed without Apply").into();
            }
        }
        if apply_net
            && let Some(net) = &self.wb.network_editor
            && *net != self.wb.network
        {
            // Saves the state too.
            self.wb.apply_network(net.clone(), &repaint(ctx));
        } else if close || modal.should_close() {
            self.wb.save_state();
        }
        if !self.wb.settings {
            self.wb.network_editor = None;
        }
        if check {
            self.wb.check_updates(&repaint(ctx));
        }
        if let Some(release) = install {
            self.wb.install_update(release, &repaint(ctx));
        }
        if restart {
            // Through the usual close, which keeps unsaved edits for the next start.
            (crate::update::RESTART).store(true, std::sync::atomic::Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// Settings' Network tab: proxy, certificates, timeout and default headers. `skipped` says
/// why the system's PAC script wasn't used.
fn network_settings(ui: &mut egui::Ui, net: &mut Network, skipped: Option<&str>) {
    ui.weak(t(
        "Stored on this machine only (in apitool.db), never exported.",
    ));
    ui.add_space(6.0);
    let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
        ui.add(
            egui::TextEdit::singleline(text)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
    };
    // In a row: right to left on its own, it took all the height left.
    let file_field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                browse(ui, text, &[], false);
                field(ui, text, hint);
            });
        });
    };

    ui.label(RichText::new(t("Proxy")).strong());
    ui.horizontal(|ui| {
        ui.radio_value(&mut net.proxy, ProxyMode::System, t("System"));
        ui.radio_value(&mut net.proxy, ProxyMode::None, t("None"));
        ui.radio_value(&mut net.proxy, ProxyMode::Manual, t("Manual"));
        ui.radio_value(&mut net.proxy, ProxyMode::Pac, t("PAC script"));
    });
    match net.proxy {
        ProxyMode::System => match net::system_auto_config() {
            _ if let Some(skipped) = skipped => {
                ui.colored_label(ORANGE, skipped);
            }
            (Some(url), _) => {
                ui.weak(tf(
                    "Windows is configured with a PAC script, which will be used:\n{}",
                    &[&url],
                ));
            }
            (None, true) => {
                ui.weak(t(
                    "Windows has \"Automatically detect settings\" on: the PAC script is \
                     looked up via WPAD (DHCP, then DNS) before the first request. If \
                     what it finds isn't a usable script, requests go out directly.",
                ));
            }
            (None, false) => {
                ui.weak(t(
                    "Uses the OS proxy settings and HTTP(S)_PROXY / NO_PROXY variables.",
                ));
            }
        },
        ProxyMode::None => {
            ui.weak(t("Connect directly, ignoring OS settings."));
        }
        ProxyMode::Manual => {
            field(
                ui,
                &mut net.proxy_url,
                t("http://user:pass@proxy.corp:8080 or socks5h://host:1080"),
            );
            field(
                ui,
                &mut net.no_proxy,
                t("Bypass: localhost,127.0.0.1,.corp.local"),
            );
        }
        ProxyMode::Pac => {
            field(
                ui,
                &mut net.pac_url,
                t("http://wpad/proxy.pac  or  C:\\path\\proxy.pac"),
            );
        }
    }

    ui.add_space(8.0);
    ui.label(RichText::new(t("Certificates")).strong());
    ui.weak(t(
        "The OS certificate store is always trusted; these are added on top.",
    ));
    file_field(ui, &mut net.ca_file, t("Extra CA bundle (PEM file path)"));
    let pfx =
        |path: &str| path.to_lowercase().ends_with(".pfx") || path.to_lowercase().ends_with(".p12");
    file_field(
        ui,
        &mut net.client_cert,
        t("Client certificate (.pem with key, or .pfx / .p12)"),
    );
    if pfx(&net.client_cert) {
        ui.add(
            egui::TextEdit::singleline(&mut net.client_cert_password)
                .password(true)
                .hint_text(t("PFX password"))
                .desired_width(f32::INFINITY),
        );
    }
    let mut removed = None;
    for (i, c) in net.host_certs.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut c.host)
                    .hint_text(t("*.corp.com or host:8443"))
                    .desired_width(150.0),
            );
            let width = if pfx(&c.cert) { 220.0 } else { 330.0 };
            ui.add(
                egui::TextEdit::singleline(&mut c.cert)
                    .hint_text(t("Certificate; empty sends none"))
                    .desired_width(width),
            );
            browse(ui, &mut c.cert, &[], false);
            if pfx(&c.cert) {
                ui.add(
                    egui::TextEdit::singleline(&mut c.password)
                        .password(true)
                        .hint_text(t("PFX password"))
                        .desired_width(100.0),
                );
            }
            if icon_button(ui, icon::TRASH, t("Remove"), None)
                .on_hover_text(t("Remove"))
                .clicked()
            {
                removed = Some(i);
            }
        });
    }
    if let Some(i) = removed {
        net.host_certs.remove(i);
    }
    if ui
        .add(icon_text(ui, icon::PLUS, t("Certificate for a host")))
        .on_hover_text(t("Checked in order before the one above"))
        .clicked()
    {
        net.host_certs.push(Default::default());
    }
    ui.checkbox(&mut net.insecure, t("Skip TLS certificate verification"));
    if net.insecure {
        ui.colored_label(
            RED,
            t("Any server certificate is accepted. Use only to diagnose CA problems."),
        );
    }

    // A heading as the other sections have: a bare row, it floated between them.
    ui.add_space(8.0);
    ui.label(RichText::new(t("Timeout")).strong());
    ui.horizontal(|ui| {
        ui.add(
            egui::DragValue::new(&mut net.timeout_secs)
                .range(1..=3600)
                .suffix(" s"),
        );
        ui.weak(t("For each request, unless its Settings tab sets its own"));
    });

    ui.add_space(8.0);
    ui.label(RichText::new(t("Default headers")).strong());
    ui.weak(t("Sent with every request that doesn't set its own."));
    egui::Grid::new("default-headers")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            ui.label("User-Agent");
            ui.horizontal(|ui| {
                // Unset follows the version; typing pins a value of its own.
                let mut agent = net
                    .user_agent
                    .clone()
                    .unwrap_or_else(|| crate::net::USER_AGENT.to_owned());
                let reset = net.user_agent.is_some();
                let width = if reset { 300.0 } else { 380.0 };
                let edit = egui::TextEdit::singleline(&mut agent)
                    .hint_text(t("Empty sends none"))
                    .desired_width(width);
                if ui.add(edit).changed() {
                    net.user_agent = Some(agent);
                }
                if reset
                    && icon_button(ui, icon::RESET, t("Reset"), None)
                        .on_hover_text(tf("Reset to {}", &[&crate::net::USER_AGENT]))
                        .clicked()
                {
                    net.user_agent = None;
                }
            });
            ui.end_row();
            ui.label("Accept");
            ui.add(
                egui::TextEdit::singleline(&mut net.accept)
                    .hint_text("*/*")
                    .desired_width(380.0),
            )
            .on_hover_text(t(
                "Empty still sends */*: the HTTP client always sends an Accept.",
            ));
            ui.end_row();
            ui.label("Accept-Encoding");
            ui.checkbox(&mut net.gzip, "gzip").on_hover_text(t(
                "Off: no Accept-Encoding, and a compressed body is shown as it came.",
            ));
            ui.end_row();
        });
}

/// The runner's request list: tick what runs, drag a row by its grip to reorder. True
/// when the user changed something.
fn run_order_ui(
    ui: &mut egui::Ui,
    order: &mut Vec<(PathBuf, bool)>,
    tree: &[(PathBuf, String)],
    ws: &Workspace,
) -> bool {
    let mut changed = false;
    let ticked = order.iter().filter(|(_, on)| *on).count();
    ui.horizontal(|ui| {
        let mut all = ticked == order.len();
        let label = tf("Requests ({}/{})", &[&ticked, &order.len()]);
        let some = ticked > 0 && ticked < order.len();
        if ui
            .add(egui::Checkbox::new(&mut all, label).indeterminate(some))
            .changed()
        {
            order.iter_mut().for_each(|(_, on)| *on = all);
            changed = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let reset = t("Reset to the tree's order, all ticked");
            if icon_button(ui, icon::RESET, reset, None)
                .on_hover_text(reset)
                .clicked()
            {
                *order = tree.iter().map(|(p, _)| (p.clone(), true)).collect();
                changed = true;
            }
        });
    });
    ui.separator();
    let methods: HashMap<&PathBuf, &str> = tree.iter().map(|(p, m)| (p, m.as_str())).collect();
    let (mut rows, mut dragged, mut dropped) = (Vec::with_capacity(order.len()), None, None);
    egui::ScrollArea::vertical()
        .id_salt("runner-order")
        .auto_shrink(false)
        .show(ui, |ui| {
            for (i, (path, on)) in order.iter_mut().enumerate() {
                let row = ui.horizontal(|ui| {
                    let grip = drag_grip(ui);
                    let name = ws.display_name(path);
                    let r = ui.checkbox(on, "");
                    let (enabled, ticked) = (r.enabled(), *on);
                    r.widget_info(|| {
                        let kind = egui::WidgetType::Checkbox;
                        egui::WidgetInfo::selected(kind, enabled, ticked, &name)
                    });
                    changed |= r.changed();
                    method_badge(ui, methods.get(path).copied().unwrap_or_default(), 5);
                    ui.add(egui::Label::new(name).truncate());
                    grip
                });
                if row.inner.dragged() {
                    dragged = Some(i);
                } else if row.inner.drag_stopped() {
                    dropped = Some(i);
                }
                rows.push(row.response.rect);
            }
            changed |= drag_reorder(ui, order, &rows, dragged, dropped);
        });
    changed
}

/// A row's handle for `drag_reorder`: rows move by it, as their fields take the clicks.
fn drag_grip(ui: &mut egui::Ui) -> egui::Response {
    let size = egui::vec2(icon_size(ui), button_height(ui));
    let (rect, grip) = ui.allocate_exact_size(size, egui::Sense::drag());
    icon::GRIP.paint(ui, rect, size.x, ui.visuals().weak_text_color());
    named(grip, t("Drag to change the order"), None)
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text(t("Drag to change the order"))
}

/// The room `drag_grip` takes, for rows that have none (a table's titles, its blank row,
/// rows shown under it), so their columns line up with the ones that do.
fn no_grip(ui: &mut egui::Ui) {
    let size = egui::vec2(icon_size(ui), button_height(ui));
    ui.allocate_exact_size(size, egui::Sense::hover());
}

/// How much of a row `drag_grip` takes, its spacing included.
fn grip_width(ui: &egui::Ui) -> f32 {
    icon_size(ui) + ui.spacing().item_spacing.x
}

/// Draws where the row whose grip is `dragged` would land and moves it there when it's
/// `dropped`: before the first row whose middle is below the pointer. `rows` are the
/// rows' rects, one per item. True when the order changed.
fn drag_reorder<T>(
    ui: &egui::Ui,
    items: &mut Vec<T>,
    rows: &[egui::Rect],
    dragged: Option<usize>,
    dropped: Option<usize>,
) -> bool {
    let y = ui.ctx().pointer_interact_pos().map(|p| p.y);
    let to = |y: f32| {
        rows.iter()
            .position(|r| y < r.center().y)
            .unwrap_or(rows.len())
    };
    match (dragged, dropped, y) {
        (Some(_), _, Some(y)) => {
            let at = match rows.get(to(y)) {
                Some(r) => r.top() - ui.spacing().item_spacing.y / 2.0,
                None => rows.last().map_or(0.0, |r| r.bottom() + 1.0),
            };
            // Above the first row is outside a scroll area, which would clip it.
            let at = at.max(ui.clip_rect().top() + 1.0);
            let stroke = egui::Stroke::new(2.0, ui.visuals().selection.bg_fill);
            ui.painter().hline(ui.max_rect().x_range(), at, stroke);
            false
        }
        (_, Some(from), Some(y)) => {
            let to = to(y);
            let item = items.remove(from);
            items.insert(if to > from { to - 1 } else { to }, item);
            to != from && to != from + 1
        }
        _ => false,
    }
}

/// One row of the runner's results, its saved response under it when `open`; true when
/// its name was clicked to open or close that.
fn run_item_ui(ui: &mut egui::Ui, item: &RunItem, open: bool) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.weak(format!("#{:<3}", item.iteration + 1));
        method_badge(ui, &item.method, 5);
        match item.response {
            Some(_) => {
                let name = selectable_label(ui, open, item.name.as_str());
                clicked = name.on_hover_text(t("Show or hide the response")).clicked();
            }
            None => {
                ui.label(item.name.as_str());
            }
        }
        match &item.status {
            Ok((code, ms)) => {
                ui.label(
                    RichText::new(code.to_string())
                        .strong()
                        .color(status_color(*code)),
                );
                ui.weak(format!("{ms} ms"));
            }
            Err(_) => {
                ui.colored_label(RED, "ERROR");
            }
        }
        if !item.tests.is_empty() {
            let passed = item.tests.iter().filter(|t| t.passed).count();
            let color = if passed == item.tests.len() {
                GREEN
            } else {
                RED
            };
            ui.colored_label(color, tf("{}/{} tests", &[&passed, &item.tests.len()]));
        }
    });
    let indent = 28.0;
    if let Err(e) = &item.status {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(RichText::new(e).monospace().color(RED)).selectable(true));
        });
    }
    for t in item.tests.iter().filter(|t| !t.passed) {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            let text = format!("FAIL {}: {}", t.name, t.error.as_deref().unwrap_or(""));
            ui.add(egui::Label::new(RichText::new(text).monospace().color(RED)).selectable(true));
        });
    }
    if let Some(r) = item.response.as_deref().filter(|_| open) {
        // As `curl -i` shows it, all in one text to select and copy.
        let mut text = format!("{} {} {}\n", r.version, r.status, r.reason);
        for (k, v) in &r.headers {
            text.push_str(&format!("{k}: {v}\n"));
        }
        text.push('\n');
        text.push_str(&http::pretty_json(&r.body).unwrap_or_else(|| r.body.clone()));
        ui.indent("run-response", |ui| {
            egui::ScrollArea::vertical()
                .id_salt("run-response")
                .max_height(320.0)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).monospace()).selectable(true));
                });
        });
    }
    clicked
}

impl App {
    /// The last click was in the tree, and it's still in view.
    fn tree_focused(&self) -> bool {
        self.wb.tree_focus && self.sidebar_shown() && !self.wb.show_history
    }

    /// Whether the sidebar is laid out: not when hidden, nor while `crowded`.
    fn sidebar_shown(&self) -> bool {
        !self.wb.hide_sidebar && !self.crowded
    }

    /// What F2 and Delete are for: the folder last clicked, while the tree has the focus,
    /// else the open request.
    fn tree_target(&self) -> Option<PathBuf> {
        let folder = self.wb.tree_folder.clone().filter(|_| self.tree_focused());
        // Else what's in front: the folder page shown, not the request behind it.
        let page = self.wb.folder_editor().filter(|_| self.wb.folder_shown);
        folder
            .or_else(|| page.map(|ed| ed.dir.clone()))
            .or_else(|| self.wb.open.as_ref().map(|o| o.path.clone()))
    }

    fn act(&mut self, action: Action) {
        log::debug!("action {action:?}");
        let root = self.wb.ws.collections();
        match action {
            Action::NewRequest => self.wb.new_request(),
            Action::NewFolder => self.wb.dialog = Some(Dialog::name(NameKind::NewFolder(root), "")),
            Action::NewEnv => self.wb.dialog = Some(Dialog::name(NameKind::NewEnv, "")),
            Action::Globals => self.open_env_editor(None, &[]),
            Action::RunCollection => self.wb.open_runner(root),
            Action::Capture => {
                (
                    self.wb.capture_shown,
                    self.wb.runner_shown,
                    self.wb.folder_shown,
                ) = (true, false, false)
            }
            Action::ImportAny => {
                self.wb.dialog = Some(Dialog::Paste {
                    text: String::new(),
                    note: String::new(),
                });
            }
            Action::Network => {
                (self.wb.settings, self.wb.settings_tab) = (true, SettingsTab::Network)
            }
            Action::Cookies => self.wb.cookie_manager = true,
            Action::Sidebar => {
                self.wb.hide_sidebar = !self.wb.hide_sidebar;
                self.wb.save_state();
            }
            Action::SideBySide => {
                self.wb.side_by_side = !self.wb.side_by_side;
                self.wb.save_state();
            }
            Action::Response => {
                self.wb.hide_response = !self.wb.hide_response;
                self.wb.save_state();
            }
            Action::Settings => self.wb.settings = true,
            Action::Shortcuts => self.wb.dialog = Some(Dialog::Shortcuts),
        }
    }
}

/// A tree row as drawn this frame: where a drop lands, and the order Shift+click picks in.
struct TreeRow {
    path: PathBuf,
    rect: egui::Rect,
    /// For a folder, whether it's open.
    folder: Option<bool>,
}

/// Where what's held over the tree would go.
#[derive(Debug, PartialEq)]
enum DropAt {
    Into(PathBuf),
    /// Next to that row: after it, else before.
    Beside(PathBuf, bool),
}

/// What the tree is drawn with, besides its nodes.
struct TreeView<'a> {
    /// Its folders are collections.
    root: &'a Path,
    /// The open request: highlighted while nothing is picked and no folder is clicked.
    open: Option<&'a Path>,
    /// `App::tree_folder`: highlighted instead of the open request.
    folder: Option<&'a Path>,
    /// Picked with Ctrl or Shift+click, to move or delete together.
    picked: &'a [PathBuf],
    statuses: &'a HashMap<PathBuf, u16>,
    /// Folders for which this is true are opened, so what a filter found or a drop moved
    /// is in view.
    expand: &'a dyn Fn(&Path) -> bool,
}

/// Kept free at a row's right end for its "⋯", so the button never covers the name: the
/// icon and the button's padding. A fixed 26 px fell short once controls grew to 22 pt, and
/// the button outgrew it, widening the sidebar a few pixels every frame.
fn more_width(ui: &egui::Ui) -> f32 {
    icon_size(ui) + 2.0 * ui.spacing().button_padding.x
}

fn tree_ui(
    ui: &mut egui::Ui,
    nodes: &[Node],
    view: &TreeView,
    rows: &mut Vec<TreeRow>,
    actions: &mut Vec<TreeAction>,
) {
    for node in nodes {
        match node {
            Node::Folder {
                name,
                path,
                children,
                sort,
            } => {
                let id = egui::Id::new(("tree-folder", path));
                // Reveal the open request on startup instead of hiding it in a collapsed folder.
                let default_open = view.open.is_some_and(|s| s.starts_with(path));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    default_open,
                );
                if (view.expand)(path) {
                    state.set_open(true);
                }
                let open = state.is_open();
                let caret = if open {
                    icon::CHEVRON_DOWN
                } else {
                    icon::CHEVRON_RIGHT
                };
                let collection = path.parent() == Some(view.root);
                let lead = |ui: &mut egui::Ui| {
                    let weak = Some(ui.visuals().weak_text_color());
                    icon_label(ui, caret, weak);
                    if collection {
                        icon_label(ui, icon::LAYERS, weak);
                    }
                };
                let picked = match view.picked.is_empty() {
                    true => view.folder == Some(path.as_path()),
                    false => view.picked.contains(path),
                };
                let row = tree_row(ui, path, name, picked, lead, None);
                rows.push(TreeRow {
                    path: path.clone(),
                    rect: row.rect,
                    folder: Some(open),
                });
                if row.clicked() {
                    match ui.input(|i| i.modifiers.command) {
                        true => actions.push(TreeAction::Pick(path.clone())),
                        false => {
                            state.toggle(ui);
                            actions.push(TreeAction::Folder(path.clone()));
                            // Its page, where what it gives its requests is edited.
                            actions.push(TreeAction::FolderPage(path.clone()));
                        }
                    }
                }
                // As a click: its menu's F2 and Delete are then for it.
                if row.secondary_clicked() {
                    actions.push(TreeAction::Folder(path.clone()));
                }
                if row.drag_started() {
                    actions.push(TreeAction::Drag(path.clone()));
                }
                let own = |ui: &mut egui::Ui, a: &mut Vec<TreeAction>| {
                    folder_menu(ui, path, name, collection, *sort, a)
                };
                row.context_menu(|ui| row_menu(ui, view.picked, path, actions, own));
                more_button(ui, &row, path, |ui| {
                    row_menu(ui, view.picked, path, actions, own)
                });
                state.show_body_indented(&row, ui, |ui| tree_ui(ui, children, view, rows, actions));
            }
            Node::Request {
                name, path, method, ..
            } => {
                let picked = match view.picked.is_empty() {
                    true => view.open == Some(path.as_path()) && view.folder.is_none(),
                    false => view.picked.contains(path),
                };
                let status = (view.statuses.get(path)).map(|&status| {
                    let text = RichText::new(status.to_string()).small();
                    (text.color(status_color(status)), t("Last response"))
                });
                let lead = |ui: &mut egui::Ui| {
                    method_badge(ui, method, 5);
                };
                let row = tree_row(ui, path, name, picked, lead, status);
                rows.push(TreeRow {
                    path: path.clone(),
                    rect: row.rect,
                    folder: None,
                });
                let modifiers = ui.input(|i| i.modifiers);
                if row.clicked() && modifiers.command {
                    actions.push(TreeAction::Pick(path.clone()));
                } else if row.clicked() && modifiers.shift {
                    actions.push(TreeAction::PickTo(path.clone()));
                } else if row.double_clicked() {
                    actions.push(TreeAction::Open(path.clone(), true));
                } else if row.clicked() {
                    actions.push(TreeAction::Open(path.clone(), false));
                }
                if row.drag_started() {
                    actions.push(TreeAction::Drag(path.clone()));
                }
                let own =
                    |ui: &mut egui::Ui, a: &mut Vec<TreeAction>| request_menu(ui, path, name, a);
                row.context_menu(|ui| row_menu(ui, view.picked, path, actions, own));
                more_button(ui, &row, path, |ui| {
                    row_menu(ui, view.picked, path, actions, own)
                });
            }
        }
    }
}

/// One tree row across the whole width: a click or a drag anywhere on it counts (not just
/// on the name), and the name is cut short before `right` and the room kept for "⋯".
fn tree_row(
    ui: &mut egui::Ui,
    path: &Path,
    name: &str,
    selected: bool,
    lead: impl FnOnce(&mut egui::Ui),
    right: Option<(RichText, &str)>,
) -> egui::Response {
    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    // By path, so a row held in a drag stays the same widget while the tree changes.
    let id = egui::Id::new(("tree-row", path));
    let row = ui.interact(rect, id, egui::Sense::click_and_drag());
    row.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, name)
    });
    let mut visuals = ui.style().interact_selectable(&row, selected);
    if selected {
        // A sidebar's selection is a quiet gray on the Mac, the text as it was: the
        // accent is for what's being acted on, and the open request's tab has it.
        visuals.weak_bg_fill = match ui.visuals().dark_mode {
            true => Color32::from_white_alpha(26),
            false => Color32::from_black_alpha(24),
        };
        visuals.fg_stroke.color = ui.visuals().strong_text_color();
    }
    if selected || row.hovered() {
        (ui.painter()).rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
    }
    let pad = ui.spacing().button_padding.x;
    let mut content = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(pad, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    lead(&mut content);
    let galley = |text: RichText, wrap, width, style| {
        egui::WidgetText::from(text).into_galley(&content, Some(wrap), width, style)
    };
    let right = right.map(|(text, hover)| {
        let wrap = egui::TextWrapMode::Extend;
        let size = galley(text.clone(), wrap, f32::INFINITY, egui::TextStyle::Small).size();
        (text, hover, size)
    });
    let more = more_width(&content);
    let room = more + right.as_ref().map_or(0.0, |(_, _, size)| size.x + pad);
    let width = (content.available_width() - room).max(0.0);
    let text = galley(
        name.into(),
        egui::TextWrapMode::Truncate,
        width,
        egui::TextStyle::Button,
    );
    let color = visuals.text_color();
    // Before the status is put: `put` moves the cursor past it.
    let pos = egui::pos2(
        content.cursor().left(),
        rect.center().y - text.size().y / 2.0,
    );
    // A label, unlike the name: it has its own tooltip, and takes no clicks from the row.
    if let Some((text, hover, size)) = right {
        let min = egui::pos2(rect.right() - more - size.x, rect.center().y - size.y / 2.0);
        let label = egui::Label::new(text).selectable(false);
        content
            .put(egui::Rect::from_min_size(min, size), label)
            .on_hover_text(hover);
    }
    ui.painter().galley(pos, text, color);
    row
}

/// The picked rows' menu when this row is one of several picked, else the row's own.
fn row_menu(
    ui: &mut egui::Ui,
    picked: &[PathBuf],
    path: &Path,
    actions: &mut Vec<TreeAction>,
    own: impl FnOnce(&mut egui::Ui, &mut Vec<TreeAction>),
) {
    if picked.len() < 2 || !picked.iter().any(|p| p == path) {
        return own(ui, actions);
    }
    let delete = menu_item(
        ui,
        Some(icon::TRASH),
        &tf("Delete {} items", &[&picked.len()]),
    );
    if ui.add(delete.shortcut_text(delete_key(ui.ctx()))).clicked() {
        actions.push(TreeAction::Dialog(Dialog::Delete(picked.to_vec())));
        ui.close();
    }
}

/// What deletes the tree's row in menus: Delete, or ⌘⌫ on a Mac, whose keyboards have
/// none. Either works everywhere.
fn delete_key(ctx: &egui::Context) -> String {
    match ctx.os() == egui::os::OperatingSystem::Mac {
        true => shortcut_label(
            ctx,
            &KeyboardShortcut::new(Modifiers::COMMAND, Key::Backspace),
        ),
        false => shortcut_label(ctx, &KeyboardShortcut::new(Modifiers::NONE, Key::Delete)),
    }
}

/// `format_shortcut`, the key as its symbol on every system: without a Mac's ⌘ glyphs egui
/// spells it out, "Ctrl+Backslash", "Ctrl+Comma", where apps write Ctrl+\ and Ctrl+,.
fn shortcut_label(ctx: &egui::Context, k: &KeyboardShortcut) -> String {
    let text = ctx.format_shortcut(k);
    match text.strip_suffix(k.logical_key.name()) {
        Some(mods) => format!("{mods}{}", k.logical_key.symbol_or_name()),
        None => text,
    }
}

/// Where something held at height `y` goes: beside a request by its nearer half; beside a
/// folder over its top quarter (or the bottom one, when closed), else into it; below every
/// row, into `root`. Rows reach halfway into the spacing between them, so there's no gap
/// where a drop does nothing.
fn drop_at(rows: &[TreeRow], y: f32, gap: f32, root: &Path) -> Option<DropAt> {
    if rows.first().is_some_and(|r| y < r.rect.top() - gap / 2.0) {
        return None;
    }
    let Some(row) = rows.iter().find(|r| y < r.rect.bottom() + gap / 2.0) else {
        return Some(DropAt::Into(root.to_owned()));
    };
    let f = (y - row.rect.top()) / row.rect.height();
    let path = row.path.clone();
    Some(match row.folder {
        None => DropAt::Beside(path, f >= 0.5),
        Some(_) if f < 0.25 => DropAt::Beside(path, false),
        Some(false) if f > 0.75 => DropAt::Beside(path, true),
        Some(_) => DropAt::Into(path),
    })
}

/// While rows are held over the tree: scrolls it near its edges, shows where they would
/// land, and moves them there on release. `rest` is the space under the last row.
fn tree_drop(
    ui: &egui::Ui,
    rows: &[TreeRow],
    rest: egui::Rect,
    root: &Path,
    actions: &mut Vec<TreeAction>,
) {
    let ctx = ui.ctx();
    let held = egui::DragAndDrop::payload::<Vec<PathBuf>>(ctx);
    let (Some(held), Some(p)) = (held, ctx.pointer_latest_pos()) else {
        return;
    };
    let view = ui.clip_rect();
    // Near an edge, or past it, the tree scrolls that way, faster the closer: a folder out
    // of view is still in reach.
    const EDGE: f32 = 32.0;
    if view.x_range().contains(p.x) {
        let speed = (view.top() + EDGE - p.y).max(0.0) - (p.y - view.bottom() + EDGE).max(0.0);
        // Only while there's more that way: at the end it would repaint for nothing.
        let content = ui.min_rect();
        let more = (speed > 0.0 && content.top() < view.top() - 0.5)
            || (speed < 0.0 && content.bottom() > view.bottom() + 0.5);
        if more {
            let delta = egui::vec2(0.0, speed.clamp(-EDGE, EDGE) / 2.0);
            ui.scroll_with_delta_animation(delta, egui::style::ScrollAnimation::none());
            ctx.request_repaint();
        }
    }
    if !view.contains(p) {
        return;
    }
    let gap = ui.spacing().item_spacing.y;
    let Some(at) = drop_at(rows, p.y, gap, root) else {
        return;
    };
    let dir = match &at {
        DropAt::Into(dir) => dir.as_path(),
        DropAt::Beside(target, _) => target.parent().unwrap_or(root),
    };
    // A folder can't go inside itself.
    if held.iter().any(|h| dir.starts_with(h)) {
        return;
    }
    let rect = |path: &Path| rows.iter().find(|r| r.path == path).map(|r| r.rect);
    let painter = ui.painter();
    match &at {
        DropAt::Beside(target, after) => {
            if let Some(r) = rect(target) {
                let y = if *after { r.bottom() } else { r.top() };
                let y = y + if *after { gap } else { -gap } / 2.0;
                let stroke = egui::Stroke::new(2.0, ui.visuals().selection.stroke.color);
                painter.hline(r.x_range(), y, stroke);
            }
        }
        DropAt::Into(dir) => {
            let r = rect(dir).unwrap_or(rest);
            let stroke = ui.visuals().selection.stroke;
            let corners = ui.visuals().widgets.inactive.corner_radius;
            painter.rect_stroke(r, corners, stroke, egui::StrokeKind::Inside);
        }
    }
    if ui.input(|i| i.pointer.any_released()) {
        egui::DragAndDrop::take_payload::<Vec<PathBuf>>(ctx);
        let held = held.to_vec();
        actions.push(match at {
            DropAt::Into(dir) => TreeAction::Move(held, dir),
            DropAt::Beside(target, after) => TreeAction::Place(held, target, after),
        });
    }
}

fn folder_menu(
    ui: &mut egui::Ui,
    path: &Path,
    name: &str,
    collection: bool,
    sort: (SortBy, bool),
    actions: &mut Vec<TreeAction>,
) {
    let (rename_key, delete_key) = (shortcut_label(ui.ctx(), &RENAME), delete_key(ui.ctx()));
    let mut keyed =
        |ui: &mut egui::Ui, icon: Icon, label: &str, keys: Option<String>, a: TreeAction| {
            let button = menu_item(ui, Some(icon), label);
            let button = match keys {
                Some(keys) => button.shortcut_text(keys),
                None => button,
            };
            if ui.add(button).clicked() {
                actions.push(a);
                ui.close();
            }
        };
    let dialog = |kind| TreeAction::Dialog(Dialog::name(kind, ""));
    let path = path.to_path_buf();
    // At the top, as in Postman's menu: what a collection is mostly opened for. Last, it
    // sat under a dozen other items.
    let run = match collection {
        true => t("Run collection"),
        false => t("Run folder"),
    };
    keyed(ui, icon::PLAY, run, None, TreeAction::Run(path.clone()));
    ui.separator();
    let new_request = dialog(NameKind::NewRequest(path.clone()));
    keyed(ui, icon::FILE_PLUS, t("New request"), None, new_request);
    let new_folder = dialog(NameKind::NewFolder(path.clone()));
    keyed(ui, icon::FOLDER_PLUS, t("New folder"), None, new_folder);
    let rename = TreeAction::Dialog(Dialog::name(NameKind::Rename(path.clone()), name));
    keyed(ui, icon::PENCIL, t("Rename"), Some(rename_key), rename);
    let duplicate = TreeAction::Duplicate(path.clone());
    keyed(ui, icon::COPY_PLUS, t("Duplicate"), None, duplicate);
    let delete = TreeAction::Dialog(Dialog::Delete(vec![path.clone()]));
    keyed(ui, icon::TRASH, t("Delete"), Some(delete_key), delete);
    ui.separator();
    let mut sorted = Vec::new();
    sort_menu(ui, &path, sort, &mut sorted);
    let mut item =
        |ui: &mut egui::Ui, icon: Icon, label: &str, a: TreeAction| keyed(ui, icon, label, None, a);
    let settings = match collection {
        true => t("Collection settings…"),
        false => t("Folder settings…"),
    };
    item(
        ui,
        icon::SETTINGS,
        settings,
        TreeAction::FolderSettings(path.clone()),
    );
    let picked = copy_export_menus(ui);
    item(
        ui,
        icon::SERVER,
        t("Start mock server"),
        TreeAction::Mock(path.clone()),
    );
    actions.extend(picked.map(|(format, export)| match export {
        true => TreeAction::Export(path, format),
        false => TreeAction::Copy(path, format),
    }));
    actions.extend(sorted);
}

/// How a folder lists its requests: by hand (None), or by when made, last changed, name or
/// kind, either way. Its subfolders keep theirs.
fn sort_menu(
    ui: &mut egui::Ui,
    path: &Path,
    (by, descending): (SortBy, bool),
    actions: &mut Vec<TreeAction>,
) {
    ui.menu_button(
        menu_title(ui, icon::ARROW_UP_DOWN, t("Sort requests")),
        |ui| {
            let mut pick = |ui: &mut egui::Ui, to: (SortBy, bool), label: &str| {
                if ui.radio((by, descending) == to, label).clicked() {
                    actions.push(TreeAction::Sort(path.to_path_buf(), to.0, to.1));
                    ui.close();
                }
            };
            pick(ui, (SortBy::None, false), t("None (as arranged)"));
            for (to, label) in [
                (SortBy::Created, t("Date created")),
                (SortBy::Updated, t("Date modified")),
                (SortBy::Name, t("Name")),
                (SortBy::Type, t("Type (HTTP, GraphQL, WebSocket…)")),
                (SortBy::Method, t("Method (GET, POST…)")),
            ] {
                pick(ui, (to, if by == to { descending } else { false }), label);
            }
            ui.separator();
            ui.add_enabled_ui(by != SortBy::None, |ui| {
                pick(ui, (by, false), t("Ascending"));
                pick(ui, (by, true), t("Descending"));
            });
        },
    );
}

/// Copy as and Export, a submenu of every format each, in a folder's menu and the
/// collections' More menu alike: the format picked, and whether to a file.
fn copy_export_menus(ui: &mut egui::Ui) -> Option<(Format, bool)> {
    let mut picked = None;
    ui.menu_button(menu_title(ui, icon::COPY, t("Copy as")), |ui| {
        for format in Format::ALL {
            if ui.button(format.name()).clicked() {
                picked = Some((format, false));
            }
        }
    });
    ui.menu_button(menu_title(ui, icon::EXPORT, t("Export")), |ui| {
        for format in Format::ALL {
            if ui.button(format!("{}…", format.name())).clicked() {
                picked = Some((format, true));
            }
        }
    });
    picked
}

fn request_menu(ui: &mut egui::Ui, path: &Path, name: &str, actions: &mut Vec<TreeAction>) {
    if (ui.add(menu_item(ui, Some(icon::EXTERNAL), t("Open in new tab")))).clicked() {
        actions.push(TreeAction::OpenNew(path.to_path_buf()));
        ui.close();
    }
    ui.separator();
    let rename = menu_item(ui, Some(icon::PENCIL), t("Rename"))
        .shortcut_text(shortcut_label(ui.ctx(), &RENAME));
    if ui.add(rename).clicked() {
        let rename = Dialog::name(NameKind::Rename(path.to_path_buf()), name);
        actions.push(TreeAction::Dialog(rename));
        ui.close();
    }
    let duplicate = menu_item(ui, Some(icon::COPY_PLUS), t("Duplicate"))
        .shortcut_text(shortcut_label(ui.ctx(), &DUPLICATE));
    if ui.add(duplicate).clicked() {
        actions.push(TreeAction::Duplicate(path.to_path_buf()));
        ui.close();
    }
    let delete = menu_item(ui, Some(icon::TRASH), t("Delete")).shortcut_text(delete_key(ui.ctx()));
    if ui.add(delete).clicked() {
        actions.push(TreeAction::Dialog(Dialog::Delete(vec![path.to_path_buf()])));
        ui.close();
    }
}

/// A "⋯" at the right end of a hovered tree row, opening the row's right-click menu:
/// right-clicking is easy to miss. Not while dragging: buttons popping up on every row
/// passed made the tree look like it was moving.
fn more_button(
    ui: &mut egui::Ui,
    row: &egui::Response,
    path: &Path,
    menu: impl FnOnce(&mut egui::Ui),
) {
    let id = egui::Id::new(("tree-more", path));
    let open = egui::Popup::is_id_open(ui.ctx(), id);
    let dragging = egui::DragAndDrop::has_any_payload(ui.ctx());
    if !open && (dragging || !ui.rect_contains_pointer(row.rect)) {
        return;
    }
    let size = egui::vec2(more_width(ui), row.rect.height());
    let rect =
        egui::Rect::from_min_size(egui::pos2(row.rect.right() - size.x, row.rect.top()), size);
    let button = named(
        ui.put(
            rect,
            egui::Button::new(icon::MORE.image(ui.ctx(), icon_size(ui)))
                .image_tint_follows_text_color(true)
                .small(),
        ),
        t("More"),
        None,
    );
    egui::Popup::menu(&button).id(id).show(menu);
}

const HEADER_NAMES: &[(&str, &str)] = &[
    ("Accept", n_("media types the client takes")),
    ("Accept-Encoding", "gzip, deflate, br"),
    ("Accept-Language", "en-US, zh-TW"),
    ("Authorization", n_("credentials (or use the Auth tab)")),
    ("Cache-Control", "no-cache, max-age=0"),
    ("Connection", "keep-alive, close"),
    ("Content-Disposition", "attachment; filename=…"),
    ("Content-Encoding", "gzip"),
    ("Content-Type", n_("media type of the body")),
    ("Cookie", "name=value; …"),
    ("If-Match", n_("ETag to match")),
    ("If-Modified-Since", n_("HTTP date")),
    ("If-None-Match", n_("ETag from an earlier response")),
    ("Origin", n_("for CORS")),
    ("Pragma", "no-cache"),
    ("Range", "bytes=0-1023"),
    ("Referer", n_("the page linking here")),
    ("User-Agent", n_("client name and version")),
    ("X-API-Key", n_("API key (or use the Auth tab)")),
    ("X-Correlation-ID", n_("id to trace a call across services")),
    ("X-Forwarded-For", n_("client IP behind a proxy")),
    ("X-Request-ID", n_("id for this request")),
    ("X-Requested-With", "XMLHttpRequest"),
];

const CONTENT_TYPES: &[(&str, &str)] = &[
    ("application/json", ""),
    ("application/xml", ""),
    ("application/x-www-form-urlencoded", ""),
    (
        "multipart/form-data",
        n_("set by the Body tab's form-data mode"),
    ),
    ("text/plain", ""),
    ("text/html", ""),
    ("text/csv", ""),
    ("application/octet-stream", n_("raw bytes")),
];

/// What Send adds to the user's headers, greyed and folded away by default like Postman's
/// hidden headers: they explain the Timeline without crowding the table. Returns whether
/// the user asked to change the defaults.
fn auto_headers_ui(ui: &mut egui::Ui, auto: Vec<(String, String, &str)>) -> bool {
    if auto.is_empty() {
        return false;
    }
    ui.add_space(6.0);
    let title = RichText::new(tf("{} added on Send", &[&auto.len()])).weak();
    let mut change = false;
    egui::CollapsingHeader::new(title)
        .id_salt("auto-headers")
        .show_unindented(ui, |ui| {
            // In the columns of the table above, as `kv_table` sizes them, greyed: more rows
            // of it that Send fills in.
            let key_width = (ui.available_width() * 0.25).clamp(100.0, 200.0);
            let rest = (ui.available_width() - key_width - 90.0 - grip_width(ui)).max(120.0);
            for (name, value, from) in auto {
                ui.horizontal(|ui| {
                    no_grip(ui);
                    ui.add_visible(false, egui::Checkbox::new(&mut true, ""));
                    ui.add_enabled_ui(false, |ui| {
                        let mut name = name.as_str();
                        ui.add(egui::TextEdit::singleline(&mut name).desired_width(key_width));
                        // A credential stays hidden as in the Auth tab; "<fetched on Send>"
                        // and "Digest … (…)" only say what will go there.
                        let secret = from == "Auth" && !value.contains(['<', '…']);
                        let mut shown = value.as_str();
                        let field = egui::TextEdit::singleline(&mut shown).password(secret);
                        let field = ui.add(field.desired_width(rest * 0.6));
                        if !secret {
                            field.on_disabled_hover_text(&value);
                        }
                    });
                    ui.weak(tf("from {}", &[&from]));
                });
            }
            change = ui
                .small_button(t("Change the defaults…"))
                .on_hover_text(t(
                    "User-Agent, Accept and Accept-Encoding for every request, in Network settings. A request's own header still wins.",
                ))
                .clicked();
        });
    change
}

/// Whether secret variable values show, for the session; with `button`, the eye that
/// flips it, in the environment editor and the Variables panel.
fn secrets_eye(ui: &mut egui::Ui, button: bool) -> bool {
    let id = egui::Id::new("secrets-shown");
    let shown = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    if button
        && icon_button(ui, icon::EYE, t("Show secret values"), Some(shown))
            .on_hover_text(t("Show secret values"))
            .clicked()
    {
        ui.data_mut(|d| d.insert_temp(id, !shown));
        return !shown;
    }
    shown
}

/// Key/value grid with a trailing blank row: typing into it creates a new row, like Postman.
/// `describe` marks a request table: it gets a Description column (variables have none,
/// as in Postman). Every table but hidden secrets has Bulk Edit: pasting a list of
/// variables is as common as pasting headers. Returns whether any row changed.
fn kv_table(
    ui: &mut egui::Ui,
    id: &str,
    rows: &mut Vec<KeyValue>,
    vars: &HashMap<String, String>,
    describe: bool,
) -> bool {
    let before = rows.clone();
    // The request's own headers table: other tables (params, form, folder headers…) get
    // no header names.
    let headers = id.ends_with("headers");
    // An environment's secrets stay hidden until the eye by its title shows them, as an
    // auth secret does; the screen may be shared. The bulk text would show them too.
    let masked = id == "env-secret" && !secrets_eye(ui, false);
    if !masked {
        // The text lives in egui's memory while editing, so a half-typed line isn't
        // rewritten from the rows under the cursor.
        let bulk_id = egui::Id::new((id, "bulk"));
        let mut bulk: Option<String> = ui.data(|d| d.get_temp(bulk_id));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            let label = if bulk.is_some() {
                t("Key-Value Edit")
            } else {
                t("Bulk Edit")
            };
            // A toggle, lit while the text is shown, as hoppscotch's pencil.
            let on = Some(bulk.is_some());
            if icon_button(ui, icon::BULK, label, on)
                .on_hover_text(label)
                .clicked()
            {
                bulk = match bulk {
                    Some(_) => None,
                    None => Some(to_bulk(rows)),
                };
            }
        });
        if let Some(text) = &mut bulk {
            // Rows changed elsewhere (the URL, another request) replace the text.
            if from_bulk(text, rows) != *rows {
                *text = to_bulk(rows);
            }
            let edited = ui.add(
                egui::TextEdit::multiline(text)
                    .code_editor()
                    .hint_text(t(BULK_HINT))
                    .desired_rows(8)
                    .desired_width(f32::INFINITY),
            );
            if edited.changed() {
                *rows = from_bulk(text, rows);
            }
        }
        let shown = bulk.is_some();
        ui.data_mut(|d| match bulk {
            Some(text) => {
                d.insert_temp(bulk_id, text);
            }
            None => d.remove::<String>(bulk_id),
        });
        if shown {
            return *rows != before;
        }
    }
    // Vars and Asserts say what goes where. An assert's key is the long part, the path
    // into the response; its value is an operator.
    let (key_hint, value_hint) = match id {
        "response-vars" => (t("Variable"), "res.body.token"),
        "asserts" => ("res.body.items.length", "gt 0"),
        _ => (t("Key"), t("Value")),
    };
    // Narrower in a side-by-side pane, so the value keeps most of the room.
    let key_width = match id {
        "asserts" => (ui.available_width() * 0.5).clamp(100.0, 400.0),
        _ => (ui.available_width() * 0.25).clamp(100.0, 200.0),
    };
    // A multipart value `@path` is a file: each part picks one, as Postman's rows do.
    let files = id == "multipart";
    let buttons = if files { 118.0 } else { 90.0 } + grip_width(ui);
    let rest = (ui.available_width() - key_width - buttons).max(120.0);
    let (value_width, desc_width) = match describe {
        true => (rest * 0.6, rest * 0.4 - ui.spacing().item_spacing.x),
        false => (rest, 0.0),
    };
    let mut remove = None;
    let mut blank = KeyValue::new("", "");
    let existing = rows.len();
    // Titles over the columns, as Postman's: the hints that name them are gone once a row
    // is filled. Each starts where its fields' text does.
    if existing > 0 {
        ui.horizontal(|ui| {
            no_grip(ui);
            ui.add_visible(false, egui::Checkbox::new(&mut true, ""));
            // As wide as the field below, item spacing included; 4 is a TextEdit's margin.
            let mut title = |text: &str, width: f32| {
                ui.add_space(4.0);
                let used = ui.weak(text).rect.width();
                ui.add_space((width - 4.0 - used).max(0.0));
            };
            // Key and Value everywhere: the Vars and Asserts notes explain them by those names.
            title(t("Key"), key_width);
            title(t("Value"), value_width);
            if describe {
                title(t("Description"), desc_width);
            }
        });
    }
    let (mut rects, mut dragged, mut dropped) = (Vec::with_capacity(existing), None, None);
    // Plain rows, not egui::Grid: Grid clamps a cell to last frame's column width, so
    // text fields that start narrow stay narrow forever.
    for (i, row) in rows
        .iter_mut()
        .chain(std::iter::once(&mut blank))
        .enumerate()
    {
        let line = ui.horizontal(|ui| {
            let real = i < existing;
            let grip = if real {
                let grip = drag_grip(ui);
                ui.checkbox(&mut row.enabled, "");
                Some(grip)
            } else {
                // Invisible twins keep the blank row aligned with real rows.
                no_grip(ui);
                ui.add_visible(false, egui::Checkbox::new(&mut true, ""));
                None
            };
            // Ids are by row index, so the blank row's editor becomes row `existing` after it's
            // promoted and keeps keyboard focus mid-typing.
            let style = egui::TextStyle::Body;
            var_edit(
                ui,
                egui::Id::new((id, i, 0)),
                &mut row.key,
                vars,
                style.clone(),
                false,
                None,
                Complete::Words(if headers { HEADER_NAMES } else { &[] }),
                |e| e.hint_text(key_hint).desired_width(key_width),
            );
            if masked {
                ui.add(
                    egui::TextEdit::singleline(&mut row.value)
                        .id(egui::Id::new((id, i, 1)))
                        .password(true)
                        .hint_text(value_hint)
                        .desired_width(value_width),
                );
            } else {
                var_edit(
                    ui,
                    egui::Id::new((id, i, 1)),
                    &mut row.value,
                    vars,
                    style,
                    false,
                    None,
                    match headers && row.key.trim().eq_ignore_ascii_case("content-type") {
                        true => Complete::Words(CONTENT_TYPES),
                        false => Complete::None,
                    },
                    |e| e.hint_text(value_hint).desired_width(value_width),
                );
            }
            if describe {
                ui.add(
                    egui::TextEdit::singleline(&mut row.description)
                        .id(egui::Id::new((id, i, 2)))
                        .hint_text(t("Description"))
                        .desired_width(desc_width),
                );
            }
            if files && real {
                let mut path = row.value.strip_prefix('@').unwrap_or_default().to_owned();
                if browse(ui, &mut path, &[], false) {
                    if row.key.is_empty() {
                        let stem = Path::new(&path).file_stem().unwrap_or_default();
                        row.key = stem.to_string_lossy().into_owned();
                    }
                    row.value = format!("@{path}");
                }
            }
            if real
                && icon_button(ui, icon::TRASH, t("Remove"), None)
                    .on_hover_text(t("Remove"))
                    .clicked()
            {
                remove = Some(i);
            }
            grip
        });
        if let Some(grip) = line.inner {
            if grip.dragged() {
                dragged = Some(i);
            } else if grip.drag_stopped() {
                dropped = Some(i);
            }
            rects.push(line.response.rect);
        }
    }
    match remove {
        Some(i) => {
            rows.remove(i);
        }
        // The blank row isn't among `rects`: a row dropped past the end stays above it.
        None => {
            drag_reorder(ui, rows, &rects, dragged, dropped);
        }
    }
    if blank != KeyValue::new("", "") {
        rows.push(blank);
    }
    *rows != before
}

/// Postman's Path Variables: one row per `/:name` in the URL. The names follow the URL, so
/// only values and descriptions are edited here, laid out like `kv_table`'s rows.
fn path_vars_table(ui: &mut egui::Ui, rows: &mut [KeyValue], vars: &HashMap<String, String>) {
    if rows.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.strong(t("Path Variables"));
    // Narrower in a side-by-side pane, so the value keeps most of the room.
    let key_width = (ui.available_width() * 0.25).clamp(100.0, 200.0);
    let rest = (ui.available_width() - key_width - 90.0 - grip_width(ui)).max(120.0);
    for (i, row) in rows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            // In the URL's order: there is nothing to drag.
            no_grip(ui);
            ui.add_visible(false, egui::Checkbox::new(&mut true, ""));
            // A `&str` buffer is read-only but looks like the key fields above.
            ui.add(egui::TextEdit::singleline(&mut row.key.as_str()).desired_width(key_width));
            var_edit(
                ui,
                egui::Id::new(("path_vars", i, 1)),
                &mut row.value,
                vars,
                egui::TextStyle::Body,
                false,
                None,
                Complete::None,
                |e| e.hint_text(t("Value")).desired_width(rest * 0.6),
            );
            ui.add(
                egui::TextEdit::singleline(&mut row.description)
                    .id(egui::Id::new(("path_vars", i, 2)))
                    .hint_text(t("Description"))
                    .desired_width(rest * 0.4 - ui.spacing().item_spacing.x),
            );
        });
    }
}

const BULK_HINT: &str = n_("key: value, one per line; // in front turns a line off");

/// Beautify, a hint while it isn't JSON, and the editor.
fn json_editor(ui: &mut egui::Ui, text: &mut String, vars: &HashMap<String, String>) {
    ui.horizontal(|ui| {
        if beautify(ui).clicked()
            && let Some(pretty) = http::pretty_json(text)
        {
            *text = pretty;
        }
        if minify(ui).clicked()
            && let Some(one) = http::minify_json(text)
        {
            *text = one;
        }
        // Parsing it each frame is what an uneditable body can do without.
        if !text.trim().is_empty()
            && text.len() <= crate::varedit::MAX_EDIT
            && let Some(e) = json_error(ui.ctx(), text)
        {
            // Only a hint: `{{var}}` placeholders legitimately make the raw text invalid.
            ui.colored_label(ORANGE, tf("Not valid JSON: {}", &[&e]));
        }
    });
    code_editor(ui, "body", text, vars, Some(Lang::Json));
}

/// Why `text` isn't JSON, if it isn't. The answer for the last text asked about is kept:
/// parsing a 112 KB body was a share of every frame the pointer moved over it.
fn json_error(ctx: &egui::Context, text: &str) -> Option<String> {
    let id = egui::Id::new("json-error");
    let hash = egui::util::hash(text);
    if let Some((seen, error)) = ctx.data(|d| d.get_temp::<(u64, Option<String>)>(id))
        && seen == hash
    {
        return error;
    }
    let error = (serde_json::from_str::<serde::de::IgnoredAny>(text).err()).map(|e| e.to_string());
    ctx.data_mut(|d| d.insert_temp(id, (hash, error.clone())));
    error
}

/// A body that can only be JSON (a gRPC message, a Socket.IO auth payload), so no type
/// to pick: Form or Binary there went out as `{}`. Another type shows empty, and typing
/// makes it JSON.
fn json_body_editor(ui: &mut egui::Ui, body: &mut Body, vars: &HashMap<String, String>) {
    let mut typed = String::new();
    let text = match body {
        Body::Json { text } | Body::Text { text } => text,
        _ => &mut typed,
    };
    json_editor(ui, text, vars);
    if !typed.is_empty() {
        *body = Body::Json { text: typed };
    }
}

/// Returns true when the GraphQL explorer asked to fetch the schema.
fn body_editor(
    ui: &mut egui::Ui,
    body: &mut Body,
    operation: &mut String,
    headers: &mut Vec<KeyValue>,
    vars: &HashMap<String, String>,
    explorer: &mut Explorer,
    stash: egui::Id,
) -> bool {
    segmented(ui, |ui| {
        // A type left behind is kept under `stash` (one per request) for coming back to, as
        // Postman keeps each mode's: one stray click on None emptied a JSON body for good.
        // JSON <-> Text moves the text instead, since that switch is usually a content-type
        // correction. Built on a click only: the text moves over instead of being cloned
        // every frame.
        type Make = fn(String) -> Body;
        // No GraphQL: that is a request type of its own (GRAPHQL), as in hoppscotch and bruno.
        // Each with the Content-Type it goes out as: "Form" vs "Multipart" said nothing.
        let options: [(&str, &str, Make); 6] = [
            (t("None"), "", |_| Body::None),
            ("JSON", "application/json", |text| Body::Json { text }),
            (t("Text"), "text/plain", |text| Body::Text { text }),
            (t("Form"), "application/x-www-form-urlencoded", |_| {
                Body::Form { fields: Vec::new() }
            }),
            (t("Multipart"), "multipart/form-data", |_| Body::Multipart {
                parts: Vec::new(),
            }),
            (t("Binary"), "application/octet-stream", |_| Body::File {
                path: String::new(),
            }),
        ];
        let now = match &*body {
            Body::None => 0,
            Body::Json { .. } => 1,
            Body::Text { .. } => 2,
            Body::Form { .. } => 3,
            Body::Multipart { .. } => 4,
            // Base64 and hex are Binary too, typed instead of read from a file.
            Body::File { .. } | Body::Base64 { .. } | Body::Hex { .. } => 5,
            Body::GraphQL { .. } => options.len(),
        };
        let mut chosen = None;
        for (i, (label, mime, make)) in options.into_iter().enumerate() {
            let mut r = selectable_label(ui, i == now, label);
            if !mime.is_empty() {
                r = r.on_hover_text(mime);
            }
            if r.clicked() && i != now {
                chosen = Some((i, make));
            }
        }
        if let Some((i, make)) = chosen {
            *body = match std::mem::take(body) {
                Body::Json { text } | Body::Text { text } if matches!(i, 1 | 2) => make(text),
                old => ui
                    .data_mut(|d| {
                        d.insert_temp(stash.with(now), old);
                        d.remove_temp::<Body>(stash.with(i))
                    })
                    .unwrap_or_else(|| make(String::new())),
            };
        }
    });
    ui.add_space(4.0);
    match body {
        Body::None => {
            ui.weak(t("This request has no body."));
        }
        Body::Json { text } => json_editor(ui, text, vars),
        Body::Text { text } => {
            // The language is the Content-Type header row, as Postman imports come in: one
            // place to see and change it.
            let typed =
                (headers.iter()).find(|h| h.enabled && h.key.eq_ignore_ascii_case("content-type"));
            let typed = typed.map(|h| h.value.to_lowercase()).unwrap_or_default();
            let shown = RAW_TYPES.iter().find(|(_, mime)| {
                !mime.is_empty() && typed.contains(&mime[mime.find('/').unwrap_or(0) + 1..])
            });
            let shown = shown.map_or("Text", |(label, _)| *label);
            ui.horizontal(|ui| {
                // The header's own name: what the combo changes, untranslated as in the table.
                ui.label("Content-Type");
                combo("raw-type")
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for (label, mime) in RAW_TYPES {
                            if selectable_label(ui, shown == label, label).clicked() {
                                headers.retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
                                if !mime.is_empty() {
                                    headers.push(KeyValue::new("Content-Type", mime));
                                }
                            }
                        }
                    })
                    .response
                    .on_hover_text(t("Sets the Content-Type header"));
                if shown == "XML"
                    && beautify(ui).clicked()
                    && let Some(pretty) = http::pretty_xml(text)
                {
                    *text = pretty;
                }
            });
            let lang = match shown {
                "XML" | "HTML" => Some(Lang::Xml),
                "JavaScript" => Some(Lang::JavaScript),
                _ => None,
            };
            code_editor(ui, "body", text, vars, lang);
        }
        Body::Form { fields } => {
            kv_table(ui, "form", fields, vars, true);
        }
        Body::Multipart { parts } => {
            ui.weak(t("A value starting with @ uploads that file, e.g. @files/photo.png (relative to the workspace). Or drop files here."));
            let mut files = dropped_files(ui);
            if ui
                .add(icon_text(ui, icon::PLUS, t("File…")).small())
                .on_hover_text(t("Add a file part"))
                .clicked()
                && let Some(file) = pick_file("", &[], false)
            {
                files.push(PathBuf::from(file));
            }
            for path in files {
                let key = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                parts.push(KeyValue::new(key, format!("@{}", path.display())));
            }
            kv_table(ui, "multipart", parts, vars, true);
            for p in parts.iter().filter(|p| p.enabled) {
                if let Some(file) = p.value.strip_prefix('@')
                    && !file.contains("{{")
                    && !Path::new(file).is_file()
                {
                    ui.colored_label(ORANGE, tf("File not found: {}", &[&file]));
                }
            }
        }
        binary @ (Body::File { .. } | Body::Base64 { .. } | Body::Hex { .. }) => {
            binary_editor(ui, binary, vars);
        }
        Body::GraphQL { query, variables } => {
            return graphql_editor(ui, query, variables, operation, vars, explorer);
        }
    }
    false
}

/// Binary: a file's bytes, or bytes typed as Base64 or hex. Switching between the two
/// writes the same bytes the other way.
fn binary_editor(ui: &mut egui::Ui, body: &mut Body, vars: &HashMap<String, String>) {
    use base64::Engine as _;
    let mut pick = None;
    ui.horizontal(|ui| {
        for (label, which) in [(t("File"), 0), ("Base64", 1), ("Hex", 2)] {
            let current = matches!(
                (&*body, which),
                (Body::File { .. }, 0) | (Body::Base64 { .. }, 1) | (Body::Hex { .. }, 2)
            );
            if selectable_label(ui, current, label).clicked() && !current {
                pick = Some(which);
            }
        }
    });
    if let Some(which) = pick {
        let typed = match &*body {
            Body::Base64 { text } | Body::Hex { text } => text.clone(),
            _ => String::new(),
        };
        // `{{variables}}` only decode once filled in: such text moves over as it is.
        let bytes = (body.typed_bytes())
            .and_then(Result::ok)
            .filter(|_| !typed.contains("{{"));
        *body = match which {
            0 => Body::File {
                path: String::new(),
            },
            1 => Body::Base64 {
                text: bytes.map_or(typed, |b| {
                    base64::engine::general_purpose::STANDARD.encode(b)
                }),
            },
            _ => Body::Hex {
                text: bytes.map_or(typed, |b| model::encode_hex(&b)),
            },
        };
    }
    let decoded = body.typed_bytes();
    let base64 = matches!(body, Body::Base64 { .. });
    match body {
        Body::File { path } => {
            ui.weak(t("The file's bytes are the body, as they are. Content-Type comes from the extension unless set under Headers. Or drop a file here."));
            if let Some(dropped) = dropped_files(ui).pop() {
                *path = dropped.display().to_string();
            }
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    browse(ui, path, &[], false);
                    var_edit(
                        ui,
                        egui::Id::new("body-file"),
                        path,
                        vars,
                        egui::TextStyle::Monospace,
                        false,
                        None,
                        Complete::None,
                        |e| {
                            e.hint_text(t("path/to/file (relative to the workspace)"))
                                .desired_width(f32::INFINITY)
                        },
                    );
                });
            });
            if !path.trim().is_empty() && !path.contains("{{") {
                match std::fs::metadata(&*path) {
                    Ok(m) if m.is_file() => {
                        let mime = mime_guess::from_path(&*path).first_or_octet_stream();
                        ui.weak(format!("{} · {mime}", human_size(m.len() as usize)));
                    }
                    _ => {
                        ui.colored_label(ORANGE, tf("File not found: {}", &[&path]));
                    }
                }
            }
        }
        Body::Base64 { text } | Body::Hex { text } => {
            let hint = match base64 {
                true => "SGVsbG8sIHdvcmxk",
                false => "48 65 6c 6c 6f  or  0x48,0x65",
            };
            var_edit(
                ui,
                egui::Id::new("body-bytes"),
                text,
                vars,
                egui::TextStyle::Monospace,
                true,
                None,
                Complete::None,
                |e| {
                    e.hint_text(hint)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY)
                },
            );
            match decoded {
                _ if text.contains("{{") => {
                    ui.weak(t("Decoded when sent, once its variables are filled in."));
                }
                Some(Ok(bytes)) => {
                    ui.weak(tf(
                        "{} as sent · application/octet-stream unless set under Headers",
                        &[&human_size(bytes.len())],
                    ));
                }
                Some(Err(e)) => {
                    ui.colored_label(ORANGE, e);
                }
                None => {}
            }
        }
        _ => {}
    }
}

/// Files dropped on the window this frame, relative to the workspace when inside it so they
/// still work after a git clone. A file dropped while a dialog is up is the dialog's (Import
/// from Postman).
fn dropped_files(ui: &egui::Ui) -> Vec<PathBuf> {
    if ui.ctx().memory(|m| m.top_modal_layer().is_some()) {
        return Vec::new();
    }
    let workspace = std::env::current_dir().unwrap_or_default();
    ui.input(|i| {
        let files = i.raw.dropped_files.iter().map(|f| f.path().to_owned());
        files
            .map(|p| {
                p.strip_prefix(&workspace)
                    .map(Path::to_path_buf)
                    .unwrap_or(p)
            })
            .collect()
    })
}

/// One schema field; when its type has fields (or values) of its own, a ▸ opens them, as
/// deep as wanted. With `click` saying what a click does, the fields under it can be
/// clicked too; returns the clicked one's path of field names, from this one down.
fn schema_field(
    ui: &mut egui::Ui,
    schema: &crate::graphql::Schema,
    f: &crate::graphql::Field,
    id: egui::Id,
    click: Option<&str>,
) -> Option<Vec<String>> {
    let args: Vec<_> = f.args.iter().map(|(n, t)| format!("{n}: {t}")).collect();
    let args = match args.is_empty() {
        true => String::new(),
        false => format!("({})", args.join(", ")),
    };
    // An enum value has no type.
    let label = match f.ty.is_empty() {
        true => f.name.clone(),
        false => format!("{}{args}: {}", f.name, f.ty),
    };
    let mut hover = f.description.clone();
    if let Some(click) = click {
        if !hover.is_empty() {
            hover.push_str("\n\n");
        }
        hover.push_str(click);
    }
    let sense = match click {
        Some(_) => egui::Sense::click(),
        None => egui::Sense::hover(),
    };
    let line = |ui: &mut egui::Ui| {
        let line = ui.add(egui::Label::new(RichText::new(label).monospace()).sense(sense));
        match hover.is_empty() {
            true => line,
            false => line.on_hover_text(hover),
        }
    };
    // A screen reader's click comes through whatever the sense.
    let clicked =
        |r: &egui::Response| (click.is_some() && r.clicked()).then(|| vec![f.name.clone()]);
    let Some(fields) = schema.fields_of(&f.base) else {
        // Where a ▸ would be, so the names line up.
        let row = ui.horizontal(|ui| {
            ui.add_space(ui.spacing().indent);
            line(ui)
        });
        return clicked(&row.inner);
    };
    let state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let mut picked = None;
    let (_, header, _) = state.show_header(ui, line).body(|ui| {
        for sub in fields {
            // An enum's values aren't fields to select.
            let click = click
                .filter(|_| !sub.ty.is_empty())
                .map(|_| t("Click to add this field to the query."));
            if let Some(path) = schema_field(ui, schema, sub, id.with(&sub.name), click) {
                picked = Some([vec![f.name.clone()], path].concat());
            }
        }
    });
    clicked(&header.inner).or(picked)
}

/// Query and variables on the left, schema explorer on the right. Returns true when
/// the user asked to fetch the schema.
fn graphql_editor(
    ui: &mut egui::Ui,
    query: &mut String,
    variables: &mut String,
    operation: &mut String,
    vars: &HashMap<String, String>,
    ex: &mut Explorer,
) -> bool {
    let mut fetch = false;
    let mut insert = None;
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        // The query scrolls on its own above a divider to drag, as in Postman: a long one
        // used to push the variables out of sight. Drawn in reading order, unlike a bottom
        // panel, so Tab still goes from the query to its variables.
        let split = egui::Id::new("gql-variables-height");
        let total = ui.available_height();
        let row = ui.spacing().interact_size.y;
        let vars_h: f32 = ui.data(|d| d.get_temp(split)).unwrap_or(total * 0.4);
        let vars_h = vars_h.clamp(80.0_f32.min(total / 2.0), (total - 4.0 * row).max(80.0));
        ui.horizontal(|ui| {
            ui.label(t("Query"));
            // A document of several operations runs only the named one, as in Insomnia.
            let names = crate::graphql::operation_names(query);
            if let Some(shown) = crate::graphql::operation_name(query, operation) {
                combo("gql-operation")
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for n in names {
                            selectable_value(ui, operation, n.clone(), n);
                        }
                    })
                    .response
                    .on_hover_text(t("The operation to run"));
            }
            let hint = t("One field per line. A query with # comments is left as it is.");
            if !query.trim().is_empty()
                && beautify(ui).on_hover_text(hint).clicked()
                && let Some(laid_out) = crate::graphql::pretty(query)
            {
                *query = laid_out;
            }
        });
        let schema = ex.schema.as_ref().and_then(|s| s.as_ref().ok());
        let fields = |text: &str, at: usize| schema?.complete(text, at);
        let query_h = (total - vars_h - 2.0 * row - 8.0).max(row);
        // Down to the divider: 8 rows left the rest of its space empty, and whole rows of
        // text left up to two lines' gap once controls grew to 22 pt.
        egui::ScrollArea::vertical()
            .id_salt("gql-query-scroll")
            .auto_shrink(false)
            .max_height(query_h)
            .show(ui, |ui| {
                var_edit(
                    ui,
                    egui::Id::new("gql-query"),
                    query,
                    vars,
                    egui::TextStyle::Monospace,
                    true,
                    Some(Lang::GraphQl),
                    Complete::At(&fields),
                    |e| {
                        e.code_editor()
                            .hint_text(t(
                                "Fetch the schema and click a field →\nor type a query here: its fields complete as you type.",
                            ))
                            .desired_rows(4)
                            .min_size(egui::vec2(0.0, query_h))
                            .desired_width(f32::INFINITY)
                    },
                );
            });
        let (rect, divider) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 8.0), egui::Sense::drag());
        let stroke = match divider.hovered() || divider.dragged() {
            true => ui.visuals().widgets.hovered.fg_stroke,
            false => ui.visuals().widgets.noninteractive.bg_stroke,
        };
        ui.painter().hline(rect.x_range(), rect.center().y, stroke);
        let divider = divider.on_hover_cursor(egui::CursorIcon::ResizeVertical);
        if divider.dragged() {
            let h = vars_h - divider.drag_delta().y;
            ui.data_mut(|d| d.insert_temp(split, h));
        }
        ui.horizontal(|ui| {
            ui.label(t("Variables"));
            ui.add_space(4.0);
            segmented(ui, |ui| {
                sub_tab(ui, &mut ex.vars_json, false, t("Form"), false);
                sub_tab(ui, &mut ex.vars_json, true, "JSON", false);
            });
            let mut random = !ex.blank;
            ui.checkbox(&mut random, t("Fill in values")).on_hover_text(t(
                "On: a variable or field added gets a random value of its type, as gRPC's Fill body does. Off: it starts empty.",
            ));
            ex.blank = !random;
            // Checked as sent: `{{n}}` may stand unquoted for a number.
            let text = graphql::without_variables(variables);
            if !variables.trim().is_empty()
                && let Err(e) = serde_json::from_str::<serde::de::IgnoredAny>(&text)
            {
                ui.colored_label(ORANGE, tf("Not valid JSON: {}", &[&e]));
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("gql-variables-scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                if ex.vars_json {
                    var_edit(
                        ui,
                        egui::Id::new("gql-variables"),
                        variables,
                        vars,
                        egui::TextStyle::Monospace,
                        true,
                        Some(Lang::Json),
                        Complete::None,
                        |e| {
                            e.code_editor()
                                .hint_text("{ \"id\": \"{{userId}}\" }")
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                        },
                    );
                } else {
                    let schema = ex.schema.as_ref().and_then(|s| s.as_ref().ok());
                    variables_form(ui, query, variables, vars, schema, !ex.blank);
                }
            });

        let ui = &mut cols[1];
        ui.horizontal(|ui| {
            ui.strong(t("Schema"));
            if ex.loading {
                icon_label(ui, icon::HOURGLASS, None);
            } else {
                let name = match ex.schema.is_some() {
                    true => t("Refresh"),
                    false => t("Fetch schema"),
                };
                let button = icon_button(ui, icon::REFRESH, name, None).on_hover_text(name);
                fetch = button
                    .on_hover_text(t("Introspect using this request's URL, headers and auth"))
                    .clicked();
            }
            if let Some(Ok(_)) = ex.schema {
                let mut add = !ex.replace;
                ui.checkbox(&mut add, t("Add to the query")).on_hover_text(t(
                    "On: a clicked field joins the query, so one query can ask for several. Off: a root field replaces the query.",
                ));
                ex.replace = !add;
            }
        });
        match &ex.schema {
            None => {
                ui.weak(t("Fetch the schema to browse its queries, mutations and subscriptions."));
            }
            Some(Err(e)) => {
                ui.colored_label(RED, e.as_str());
            }
            Some(Ok(schema)) => {
                ui.weak(tf("from {}", &[&ex.url]));
                ui.add(
                    egui::TextEdit::singleline(&mut ex.filter)
                        .hint_text(t("Filter fields"))
                        .desired_width(f32::INFINITY),
                );
                let filter = ex.filter.to_lowercase();
                egui::ScrollArea::vertical()
                    .id_salt("gql-schema")
                    .show(ui, |ui| {
                        for (title, op, fields) in [
                            (t("Query"), Operation::Query, &schema.query),
                            (t("Mutation"), Operation::Mutation, &schema.mutation),
                            // Sent over a WebSocket once it's the query: `is_subscription`.
                            (t("Subscription"), Operation::Subscription, &schema.subscription),
                        ] {
                            if fields.is_empty() {
                                continue;
                            }
                            egui::CollapsingHeader::new(format!("{title} ({})", fields.len()))
                                .default_open(true)
                                .show(ui, |ui| {
                                    for f in fields
                                        .iter()
                                        .filter(|f| f.name.to_lowercase().contains(&filter))
                                    {
                                        let id =
                                            egui::Id::new(("gql", op, &f.name));
                                        let click = match ex.replace {
                                            true => t("Click to replace the query with this field."),
                                            false => t("Click to add this field to the query."),
                                        };
                                        if let Some(path) =
                                            schema_field(ui, schema, f, id, Some(click))
                                        {
                                            insert = Some((op, path));
                                        }
                                    }
                                });
                        }
                        let hit = |name: &str| name.to_lowercase().contains(&filter);
                        let types: Vec<_> = (schema.listed())
                            .filter(|(name, ty)| {
                                hit(name) || ty.fields.iter().any(|f| hit(&f.name))
                            })
                            .collect();
                        if types.is_empty() {
                            return;
                        }
                        egui::CollapsingHeader::new(tf("Types ({})", &[&types.len()]))
                            .id_salt("gql-types")
                            .show(ui, |ui| {
                                for (name, ty) in types {
                                    // As SDL writes them.
                                    let kind = match ty.kind.as_str() {
                                        "INPUT_OBJECT" => "input",
                                        "ENUM" => "enum",
                                        "INTERFACE" => "interface",
                                        _ => "type",
                                    };
                                    let title = RichText::new(format!("{kind} {name}")).monospace();
                                    egui::CollapsingHeader::new(title)
                                        .id_salt(("gql-type", name))
                                        .show(ui, |ui| {
                                            for f in &ty.fields {
                                                let id = egui::Id::new(("gql-type", name, &f.name));
                                                schema_field(ui, schema, f, id, None);
                                            }
                                        });
                                }
                            });
                    });
            }
        }
    });
    if let Some((op, path)) = insert
        && let Some(Ok(schema)) = &ex.schema
    {
        // A field joins the query where its path is, so one query can ask for several;
        // with Add off, a root field starts it over.
        let picked = match path.len() == 1 && ex.replace {
            true => schema.operation(op, &path),
            false => schema.add(op, &path, query, variables),
        };
        if let Some((text, vars)) = picked {
            *variables = match ex.blank {
                true => vars,
                false => schema.fill_nulls(&text, &vars),
            };
            *query = text;
        }
    }
    fetch
}

/// GraphQL variables as a form: a row for each variable the query declares, taking its
/// value by its type (enums and inputs by the schema too), written back into the JSON
/// text, which stays the one copy. An input object lists all its fields, nested ones in
/// the fields ticked, as Postman's does: an unticked field isn't sent. A ticked field
/// starts random of its type (`random`), or empty. A member the query or the input type
/// doesn't declare gets a row too, to edit or remove.
fn variables_form(
    ui: &mut egui::Ui,
    query: &str,
    variables: &mut String,
    vars: &HashMap<String, String>,
    schema: Option<&graphql::Schema>,
    random: bool,
) {
    use graphql::Input;
    let Some(members) = graphql::members(variables) else {
        ui.colored_label(
            ORANGE,
            t("These variables aren't a JSON object: fix them under JSON."),
        );
        return;
    };
    let declared = graphql::declared(query);
    let raw_of = |name: &str| members.iter().find(|m| m.0 == name).map(|m| m.1.clone());
    let mut lines = Vec::new();
    for d in &declared {
        let line = VarLine {
            path: vec![d.name.clone()],
            ty: d.ty.clone(),
            default: d.default.clone(),
            required: d.required(),
            known: true,
            raw: raw_of(&d.name),
            ticked: None,
            fields: false,
        };
        var_lines(&mut lines, schema, line);
    }
    for (name, raw) in &members {
        if !declared.iter().any(|d| d.name == *name) {
            lines.push(VarLine::unknown(
                vec![name.clone()],
                t("not in the query"),
                raw,
            ));
        }
    }
    if lines.is_empty() {
        ui.weak(t(
            "The query declares no variables. Declare them as in query Users($first: Int), or click a field with arguments in the schema.",
        ));
        return;
    }
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (text_color, weak) = (ui.visuals().text_color(), ui.visuals().weak_text_color());
    let label = |line: &VarLine, color: Color32| {
        let mut job = egui::text::LayoutJob::default();
        let format = |c| egui::TextFormat::simple(font.clone(), c);
        let name = &line.path[line.path.len() - 1];
        match line.path.len() {
            1 => job.append(&format!("${name}"), 0.0, format(color)),
            _ => job.append(name, 0.0, format(color)),
        }
        job.append(&format!(" {}", line.ty), 4.0, format(weak));
        job
    };
    // A field sits under its input, past the ticks.
    const INDENT: f32 = 18.0;
    let tick = ui.spacing().icon_width + ui.spacing().icon_spacing;
    let lead = |l: &VarLine| {
        (l.path.len() - 1) as f32 * INDENT + if l.ticked.is_some() { tick } else { 0.0 }
    };
    // Names and types in a column as wide as the widest, the values lined up after it.
    let widest = (lines.iter())
        .map(|l| lead(l) + ui.painter().layout_job(label(l, text_color)).size().x)
        .fold(0.0, f32::max);
    let label_width = widest.min(ui.available_width() * 0.5);
    let side = button_height(ui);
    let sample = |line: &VarLine| {
        let name = &line.path[line.path.len() - 1];
        schema.map_or(serde_json::Value::Null, |s| {
            s.sample(name, &line.ty, random)
        })
    };
    let mut edit = None;
    for line in &lines {
        let input = match line.known {
            true => Input::of(&line.ty, schema),
            false => Input::Json,
        };
        let raw = line.raw.as_deref();
        let top = line.path.len() == 1;
        let missing = line.required && raw.is_none_or(|r| r == "null");
        let shown = input.shown(raw.unwrap_or_default());
        let invalid = !line.fields && raw.is_some_and(|r| !input.valid(r));
        // A list of inputs is typed as JSON, from its fields' sample.
        let fill = schema
            .filter(|s| line.known && !line.fields && shown.is_empty() && s.is_input(&line.ty));
        let mut typed = None;
        ui.horizontal(|ui| {
            let size = egui::vec2(label_width, side);
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            let color = if missing { ORANGE } else { text_color };
            let r = ui.allocate_ui_with_layout(size, layout, |ui| {
                // Not shrunk to the text: the values start in one column.
                ui.set_width(label_width);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.add_space((line.path.len() - 1) as f32 * INDENT);
                match line.ticked {
                    Some(ticked) => {
                        let mut on = ticked;
                        let r = ui.checkbox(&mut on, label(line, color));
                        if r.changed() {
                            edit = Some((line.path.clone(), on.then(|| sample(line).to_string())));
                        }
                        r.on_hover_text(match ticked {
                            true => t("Sent; untick to leave it out"),
                            false => t("Not sent; tick to add it"),
                        })
                    }
                    None => ui.add(egui::Label::new(label(line, color)).truncate()),
                }
            });
            if missing {
                r.inner
                    .on_hover_text(t("Required: the server refuses the query without it."));
            }
            if line.fields || line.ticked == Some(false) {
                // An input object's fields are the rows below it.
                if top && line.fields {
                    let (glyph, why, value) = match raw.is_none_or(|r| r == "null") {
                        true => (icon::WAND, t("Fill in its fields"), Some(sample(line))),
                        false => (icon::TRASH, t("Leave it out"), None),
                    };
                    if icon_button(ui, glyph, why, None)
                        .on_hover_text(why)
                        .clicked()
                    {
                        edit = Some((line.path.clone(), value.map(|v| v.to_string())));
                    }
                }
                return;
            }
            let trailing = [invalid, fill.is_some(), !line.known]
                .iter()
                .filter(|b| **b)
                .count();
            let width =
                ui.available_width() - trailing as f32 * (side + ui.spacing().item_spacing.x);
            let id = egui::Id::new(("gql-var", &line.path));
            let options: Vec<&str> = match &input {
                Input::Boolean => vec!["true", "false"],
                Input::Choice(values) => values.iter().map(String::as_str).collect(),
                _ => Vec::new(),
            };
            if !options.is_empty() {
                let unset = t("(not set)");
                let current = if shown.is_empty() { unset } else { &shown[..] };
                combo(id)
                    .selected_text(RichText::new(current).monospace())
                    .width(width)
                    .show_ui(ui, |ui| {
                        for value in std::iter::once("").chain(options) {
                            let text = if value.is_empty() { unset } else { value };
                            if selectable_label(ui, shown == value, text).clicked() {
                                typed = Some(value.to_owned());
                            }
                        }
                    });
            } else {
                let mut text = shown.clone();
                let hint =
                    (line.default.as_ref()).map_or(String::new(), |d| tf("{} (default)", &[d]));
                // Lists and inputs may run over several lines.
                let json = input == Input::Json;
                let r = var_edit(
                    ui,
                    id,
                    &mut text,
                    vars,
                    egui::TextStyle::Monospace,
                    json,
                    json.then_some(Lang::Json),
                    Complete::None,
                    |e| e.hint_text(hint).desired_rows(1).desired_width(width),
                );
                if r.changed() {
                    typed = Some(text);
                }
            }
            if invalid {
                let why = match input {
                    Input::Number { whole: true } => t("Not a whole number"),
                    Input::Number { whole: false } => t("Not a number"),
                    _ => t("Not valid JSON"),
                };
                icon_label(ui, icon::WARNING, Some(ORANGE)).on_hover_text(why);
            }
            if fill.is_some()
                && icon_button(ui, icon::WAND, t("Fill in its fields"), None)
                    .on_hover_text(t("Fill in its fields"))
                    .clicked()
            {
                typed = Some(sample(line).to_string());
            }
            if !line.known
                && icon_button(ui, icon::TRASH, t("Remove"), None)
                    .on_hover_text(t("Remove"))
                    .clicked()
            {
                edit = Some((line.path.clone(), None));
            }
        });
        if let Some(typed) = typed {
            // A ticked field cleared stays sent, as an empty string or a null: unticking
            // is what leaves it out.
            let value = match (input.stored(&typed), top) {
                (None, false) if input == Input::Text => Some("\"\"".into()),
                (None, false) => Some("null".into()),
                (value, _) => value,
            };
            edit = Some((line.path.clone(), value));
        }
    }
    if let Some((path, value)) = edit
        && let Some(text) = graphql::set_member(variables, &path, value)
    {
        *variables = text;
    }
}

fn code_editor(
    ui: &mut egui::Ui,
    id: &str,
    text: &mut String,
    vars: &HashMap<String, String>,
    lang: Option<Lang>,
) {
    let rows = fill_rows(ui, egui::TextStyle::Monospace);
    var_edit(
        ui,
        egui::Id::new(id),
        text,
        vars,
        egui::TextStyle::Monospace,
        true,
        lang,
        Complete::None,
        |e| {
            e.code_editor()
                .desired_rows(rows)
                .desired_width(f32::INFINITY)
        },
    );
}

/// A Settings row's name and checkbox, the box named after the row for screen readers:
/// bare, it read as "checkbox" and nothing more.
fn check_row(ui: &mut egui::Ui, label: &str, on: &mut bool) -> egui::Response {
    setting_check(ui, label, on, &[], &mut |_, _| {})
}

/// What goes after a settings row's name: where its value comes from (see
/// `inherited_settings`), given the fields the row edits.
type Mark<'a> = dyn FnMut(&mut egui::Ui, &[&str]) + 'a;

/// A settings row's name, with its `mark`.
fn setting_label(
    ui: &mut egui::Ui,
    text: &str,
    fields: &[&str],
    mark: &mut Mark,
) -> egui::Response {
    ui.horizontal(|ui| {
        let r = ui.label(text);
        mark(ui, fields);
        r
    })
    .inner
}

/// `check_row` with a settings row's `mark`.
fn setting_check(
    ui: &mut egui::Ui,
    label: &str,
    on: &mut bool,
    fields: &[&str],
    mark: &mut Mark,
) -> egui::Response {
    ui.horizontal(|ui| {
        ui.label(label);
        mark(ui, fields);
    });
    let r = ui.checkbox(on, "");
    let (enabled, ticked) = (r.enabled(), *on);
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, ticked, label)
    });
    r
}

/// Rows for an editor to reach the bottom of its pane: a fixed 12 stopped above empty
/// space in a tall pane, and ran past a short one.
fn fill_rows(ui: &egui::Ui, style: egui::TextStyle) -> usize {
    let row = ui.text_style_height(&style);
    ((ui.available_height() - 12.0) / row).max(4.0) as usize
}

/// Rows from above, greyed under the table they add to and in its columns, as
/// `auto_headers_ui` has Send's. Returns the one whose Override was clicked, to copy into
/// the table.
fn inherited_rows(ui: &mut egui::Ui, rows: &[&(Source, KeyValue)]) -> Option<KeyValue> {
    if rows.is_empty() {
        return None;
    }
    let mut copy = None;
    ui.add_space(6.0);
    ui.weak(tf("{} inherited", &[&rows.len()]));
    let key_width = (ui.available_width() * 0.25).clamp(100.0, 200.0);
    let rest = (ui.available_width() - key_width - 90.0 - grip_width(ui)).max(120.0);
    for (from, row) in rows.iter().map(|r| (&r.0, &r.1)) {
        ui.horizontal(|ui| {
            no_grip(ui);
            ui.add_visible(false, egui::Checkbox::new(&mut true, ""));
            ui.add_enabled_ui(false, |ui| {
                let (mut key, mut value) = (row.key.as_str(), row.value.as_str());
                ui.add(egui::TextEdit::singleline(&mut key).desired_width(key_width));
                let field = egui::TextEdit::singleline(&mut value).desired_width(rest * 0.6);
                ui.add(field).on_disabled_hover_text(&row.value);
            });
            ui.weak(tf("from {}", &[&source_label(from)]));
            let over = ui.small_button(t("Override")).on_hover_text(t(
                "Copies it into the table above: change it there, or uncheck it to leave it out",
            ));
            if over.clicked() {
                copy = Some(KeyValue::new(row.key.clone(), row.value.clone()));
            }
        });
    }
    copy
}

/// `inherited`: what "Inherit from parent" currently resolves to, and where it's set.
/// `method` narrows the types offered to what that kind of request can send ("" for a
/// folder or an environment: any). True when where it's set was asked for.
/// `salt` is "" for a request, else the page's ("env", "folder"): the environment editor
/// sits over a request or folder page, and fields sharing an id both took its keys.
fn auth_editor(
    ui: &mut egui::Ui,
    auth: &mut Auth,
    vars: &HashMap<String, String>,
    inherited: Option<&(Source, Auth)>,
    method: &str,
    salt: &str,
) -> bool {
    let (user, pass) = (String::new, String::new);
    let kinds = [
        (t("Inherit from parent"), Auth::Inherit),
        (t("No auth"), Auth::None),
        (t("Bearer token"), Auth::Bearer { token: user() }),
        (
            t("Basic auth"),
            Auth::Basic {
                username: user(),
                password: pass(),
            },
        ),
        (
            t("Digest auth"),
            Auth::Digest {
                username: user(),
                password: pass(),
            },
        ),
        (t("OAuth 2.0"), Auth::OAuth2(model::OAuth2::default())),
        (
            t("API key"),
            Auth::ApiKey {
                key: user(),
                value: pass(),
                in_query: false,
            },
        ),
        (t("AWS Signature"), Auth::AwsV4(model::AwsV4::default())),
        (
            t("OAuth 1.0"),
            Auth::OAuth1(model::OAuth1 {
                signature_method: "HMAC-SHA1".into(),
                consumer_key: user(),
                consumer_secret: pass(),
                ..Default::default()
            }),
        ),
        (
            t("JWT Bearer"),
            Auth::Jwt(model::Jwt {
                algorithm: "HS256".into(),
                secret: pass(),
                payload: model::JWT_CLAIMS.into(),
                ..Default::default()
            }),
        ),
        (
            t("Hawk"),
            Auth::Hawk(model::Hawk {
                algorithm: "sha256".into(),
                ..Default::default()
            }),
        ),
        (
            t("Akamai EdgeGrid"),
            Auth::EdgeGrid(model::EdgeGrid::default()),
        ),
        (t("NTLM"), Auth::Ntlm(model::Ntlm::default())),
    ];
    let label_of = |a: &Auth| {
        let d = std::mem::discriminant(a);
        kinds
            .iter()
            .find(|(_, k)| std::mem::discriminant(k) == d)
            .map_or("", |(l, _)| *l)
    };
    // MQTT signs in with a username and password and nothing else; Digest and NTLM
    // answer an HTTP challenge, which a stream or a gRPC call never gets to see.
    let offered = |kind: &Auth| match method {
        "MQTT" => matches!(kind, Auth::Inherit | Auth::None | Auth::Basic { .. }),
        // A token too; a credentials file or an NKey is in its Settings.
        "NATS" => matches!(
            kind,
            Auth::Inherit | Auth::None | Auth::Basic { .. } | Auth::Bearer { .. }
        ),
        m if model::is_streaming(m) || m == "GRPC" => {
            !matches!(kind, Auth::Digest { .. } | Auth::Ntlm(_))
        }
        _ => true,
    };
    let current = std::mem::discriminant(&*auth);
    combo("auth")
        .width(160.0)
        .selected_text(label_of(auth))
        .show_ui(ui, |ui| {
            for (label, kind) in kinds.iter().filter(|(_, k)| offered(k)) {
                let same = std::mem::discriminant(kind) == current;
                if selectable_label(ui, same, *label).clicked() && !same {
                    *auth = kind.clone();
                }
            }
        });
    ui.add_space(4.0);
    let text = |ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str| {
        ui.label(label);
        var_edit(
            ui,
            egui::Id::new((salt, "auth", label)),
            value,
            vars,
            egui::TextStyle::Body,
            false,
            None,
            Complete::None,
            |e| e.hint_text(hint).desired_width(420.0),
        );
        ui.end_row();
    };
    // Masked until the eye shows it, except a {{reference}}: that only names where the
    // secret lives, and needs var_edit's colouring and completion, which its layouter
    // gives up masking for. Both share an id, so the `{{` that flips one into the other
    // keeps the focus and the cursor.
    let secret = |ui: &mut egui::Ui, label: &str, value: &mut String| {
        ui.label(label);
        let id = egui::Id::new((salt, "auth", label));
        let shown = id.with("shown");
        let reveal = ui.data(|d| d.get_temp(shown)).unwrap_or(false);
        let reference = value.trim_start().starts_with("{{");
        ui.horizontal(|ui| {
            // What the eye beside it leaves: the field took the whole row of a narrow
            // pane, and the eye was past the pane's edge, which every row then ran to.
            let eye = button_height(ui) + ui.spacing().item_spacing.x;
            let width = (ui.available_width() - eye - FIELD_MARGINS).min(420.0);
            if reveal || reference {
                var_edit(
                    ui,
                    id,
                    value,
                    vars,
                    egui::TextStyle::Body,
                    false,
                    None,
                    Complete::None,
                    |e| e.desired_width(width),
                );
            } else {
                let edit = egui::TextEdit::singleline(value).id(id).password(true);
                ui.add(edit.desired_width(width));
            }
            if !reference
                && icon_button(ui, icon::EYE, t("Show the secret"), Some(reveal))
                    .on_hover_text(t("Show the secret"))
                    .clicked()
            {
                ui.data_mut(|d| d.insert_temp(shown, !reveal));
            }
        });
        ui.end_row();
    };
    // A fixed label column: switching types doesn't slide the fields sideways.
    egui::Grid::new("auth-fields")
        .num_columns(2)
        .min_col_width(110.0)
        .spacing([8.0, 6.0])
        .show(ui, |ui| match auth {
            Auth::Inherit | Auth::None => {}
            Auth::Bearer { token } => text(ui, t("Token"), token, "{{token}}"),
            Auth::Basic { username, password } | Auth::Digest { username, password } => {
                text(ui, t("Username"), username, "");
                secret(ui, t("Password"), password);
            }
            Auth::AwsV4(a) => {
                text(ui, t("Access key"), &mut a.access_key, "{{aws_access_key}}");
                secret(ui, t("Secret key"), &mut a.secret_key);
                text(ui, t("Region"), &mut a.region, "us-east-1");
                text(ui, t("Service"), &mut a.service, "execute-api, s3, lambda…");
                text(
                    ui,
                    t("Session token"),
                    &mut a.session_token,
                    t("temporary credentials only"),
                );
            }
            Auth::OAuth1(o) => {
                ui.label(t("Signature"));
                // Empty after some imports: shown as what signing falls back to.
                combo("oauth1-method")
                    .selected_text(match o.signature_method.as_str() {
                        "" => "HMAC-SHA1",
                        m => m,
                    })
                    .show_ui(ui, |ui| {
                        for m in crate::oauth1::METHODS {
                            selectable_value(ui, &mut o.signature_method, m.to_owned(), m);
                        }
                    });
                ui.end_row();
                text(ui, t("Consumer key"), &mut o.consumer_key, "");
                if o.signature_method.starts_with("RSA") {
                    text(
                        ui,
                        t("Private key"),
                        &mut o.consumer_secret,
                        "{{private_key}} (PEM)",
                    );
                } else {
                    secret(ui, t("Consumer secret"), &mut o.consumer_secret);
                }
                text(
                    ui,
                    t("Access token"),
                    &mut o.token,
                    t("empty for two-legged"),
                );
                secret(ui, t("Token secret"), &mut o.token_secret);
                text(ui, t("Realm"), &mut o.realm, t("optional"));
            }
            Auth::Jwt(j) => {
                ui.label(t("Algorithm"));
                combo("jwt-alg").selected_text(j.alg()).show_ui(ui, |ui| {
                    for alg in crate::jwt::ALGORITHMS {
                        selectable_value(ui, &mut j.algorithm, alg.to_owned(), alg);
                    }
                });
                ui.end_row();
                if j.alg().starts_with("HS") {
                    secret(ui, t("Secret"), &mut j.secret);
                    ui.label("");
                    ui.checkbox(&mut j.base64_secret, t("Secret is Base64"));
                    ui.end_row();
                } else {
                    ui.label(t("Private key"));
                    var_edit(
                        ui,
                        egui::Id::new((salt, "auth", "jwt-key")),
                        &mut j.secret,
                        vars,
                        egui::TextStyle::Monospace,
                        true,
                        None,
                        Complete::None,
                        |e| {
                            e.hint_text(t("{{private_key}} or -----BEGIN PRIVATE KEY-----…"))
                                .desired_rows(3)
                                .desired_width(420.0)
                        },
                    );
                    ui.end_row();
                }
                // In the token's order: its header, then its claims.
                ui.label(t("Header"));
                var_edit(
                    ui,
                    egui::Id::new((salt, "auth", "jwt-header")),
                    &mut j.header,
                    vars,
                    egui::TextStyle::Monospace,
                    true,
                    Some(Lang::Json),
                    Complete::None,
                    |e| {
                        e.hint_text(r#"{"kid": "key-1"}"#)
                            .desired_rows(1)
                            .desired_width(420.0)
                    },
                );
                ui.end_row();
                ui.label(t("Payload"));
                var_edit(
                    ui,
                    egui::Id::new((salt, "auth", "jwt-payload")),
                    &mut j.payload,
                    vars,
                    egui::TextStyle::Monospace,
                    true,
                    Some(Lang::Json),
                    Complete::None,
                    |e| e.desired_rows(4).desired_width(420.0),
                );
                ui.end_row();
                ui.label(t("Add to"));
                ui.horizontal(|ui| {
                    selectable_value(ui, &mut j.in_query, false, t("Header"));
                    selectable_value(ui, &mut j.in_query, true, t("Query params"));
                });
                ui.end_row();
                match j.in_query {
                    false => text(ui, t("Prefix"), &mut j.prefix, "Bearer"),
                    true => text(ui, t("Parameter"), &mut j.query_key, "token"),
                }
            }
            Auth::Hawk(h) => {
                text(ui, t("Auth ID"), &mut h.id, "");
                secret(ui, t("Auth key"), &mut h.key);
                ui.label(t("Algorithm"));
                combo("hawk-alg")
                    .selected_text(match h.algorithm.as_str() {
                        "" => "sha256",
                        a => a,
                    })
                    .show_ui(ui, |ui| {
                        for alg in crate::hawk::ALGORITHMS {
                            selectable_value(ui, &mut h.algorithm, alg.to_owned(), alg);
                        }
                    });
                ui.end_row();
                text(ui, t("User"), &mut h.user, t("optional"));
                text(ui, t("Nonce"), &mut h.nonce, t("random on each Send"));
                text(ui, t("Extra data"), &mut h.ext, t("optional"));
                text(ui, t("App"), &mut h.app, t("optional"));
                text(ui, t("Delegation"), &mut h.dlg, t("optional"));
                text(ui, t("Timestamp"), &mut h.timestamp, t("now on each Send"));
                ui.label("");
                ui.checkbox(&mut h.payload_hash, t("Include payload hash"));
                ui.end_row();
            }
            Auth::EdgeGrid(e) => {
                text(ui, t("Access token"), &mut e.access_token, "akab-…");
                text(ui, t("Client token"), &mut e.client_token, "akab-…");
                secret(ui, t("Client secret"), &mut e.client_secret);
                text(
                    ui,
                    t("Base URL"),
                    &mut e.base_url,
                    t("optional: the host to sign, if not the URL's"),
                );
                text(
                    ui,
                    t("Headers to sign"),
                    &mut e.headers_to_sign,
                    "X-Header-1, X-Header-2",
                );
                text(ui, t("Max body"), &mut e.max_body, "131072");
                text(ui, t("Nonce"), &mut e.nonce, t("random on each Send"));
                text(ui, t("Timestamp"), &mut e.timestamp, t("now on each Send"));
            }
            Auth::Ntlm(n) => {
                text(ui, t("Username"), &mut n.username, "DOMAIN\\user");
                secret(ui, t("Password"), &mut n.password);
                text(ui, t("Domain"), &mut n.domain, t("optional"));
                text(ui, t("Workstation"), &mut n.workstation, t("optional"));
            }
            Auth::ApiKey {
                key,
                value,
                in_query,
            } => {
                text(ui, t("Key"), key, "X-API-Key");
                text(ui, t("Value"), value, "{{api_key}}");
                ui.label(t("Add to"));
                ui.horizontal(|ui| {
                    selectable_value(ui, in_query, false, t("Header"));
                    selectable_value(ui, in_query, true, t("Query params"));
                });
                ui.end_row();
            }
            Auth::OAuth2(o) => {
                ui.label(t("Grant"));
                use model::Grant;
                let grants = [
                    (Grant::ClientCredentials, t("Client credentials")),
                    (Grant::Password, t("Password")),
                    (Grant::AuthorizationCode, t("Authorization code")),
                    (Grant::Implicit, t("Implicit")),
                ];
                // Two lines of two where the four don't fit in one: the last was past a
                // narrow pane's edge, out of reach. Lines of their own, not a wrapped
                // row: the grid gives that one line's height, its second laid over the
                // row below.
                let per = match ui.available_width() < 420.0 {
                    true => 2,
                    false => 4,
                };
                ui.vertical(|ui| {
                    for line in grants.chunks(per) {
                        ui.horizontal(|ui| {
                            for (grant, name) in line {
                                selectable_value(ui, &mut o.grant, *grant, *name);
                            }
                        });
                    }
                });
                ui.end_row();
                let browser = matches!(
                    o.grant,
                    model::Grant::AuthorizationCode | model::Grant::Implicit
                );
                let implicit = o.grant == model::Grant::Implicit;
                if browser {
                    text(
                        ui,
                        t("Auth URL"),
                        &mut o.auth_url,
                        "https://login.example.com/oauth2/authorize",
                    );
                }
                // The implicit grant has no token request, so nothing to send these to.
                if !implicit {
                    text(
                        ui,
                        t("Token URL"),
                        &mut o.token_url,
                        "https://login.example.com/oauth2/token",
                    );
                }
                text(ui, t("Client ID"), &mut o.client_id, "");
                if !implicit {
                    secret(ui, t("Client secret"), &mut o.client_secret);
                    // Some providers take the client one way only.
                    ui.label(t("Client authentication"));
                    ui.horizontal(|ui| {
                        selectable_value(ui, &mut o.basic_auth, false, t("In the body"));
                        selectable_value(ui, &mut o.basic_auth, true, t("Basic Auth header"));
                    });
                    ui.end_row();
                }
                text(ui, t("Scope"), &mut o.scope, t("optional, space separated"));
                if o.grant == model::Grant::Password {
                    text(ui, t("Username"), &mut o.username, "");
                    secret(ui, t("Password"), &mut o.password);
                }
                if browser {
                    text(
                        ui,
                        t("Redirect URI"),
                        &mut o.redirect_uri,
                        t("http://127.0.0.1:<any free port>/callback"),
                    );
                }
            }
        });
    if let Auth::OAuth2(o) = &*auth {
        // Looked up as Send stores it: keyed by the resolved grant parameters.
        let mut missing = Vec::new();
        let mut r = |s: &str| model::resolve(s, vars, &mut missing);
        let key = model::OAuth2 {
            grant: o.grant,
            token_url: r(&o.token_url),
            client_id: r(&o.client_id),
            scope: r(&o.scope),
            username: r(&o.username),
            ..Default::default()
        };
        if let Some((token, left)) = crate::auth::token_status(&key) {
            ui.horizontal_wrapped(|ui| {
                match left.is_zero() {
                    true => ui.label(t("The token has expired; Send gets a new one.")),
                    false => {
                        let chars: Vec<char> = token.chars().collect();
                        let short = match chars.len() > 16 {
                            true => format!(
                                "{}…{}",
                                String::from_iter(&chars[..8]),
                                String::from_iter(&chars[chars.len() - 4..])
                            ),
                            false => token.clone(),
                        };
                        let mins = left.as_secs().div_ceil(60).to_string();
                        ui.label(tf("Token {}, expires in {} min", &[&short, &mins]))
                    }
                };
                if icon_button(ui, icon::COPY, t("Copy"), None)
                    .on_hover_text(t("Copy"))
                    .clicked()
                {
                    ui.ctx().copy_text(token.clone());
                }
                let forget = icon_button(ui, icon::TRASH, t("Forget"), None);
                if forget
                    .on_hover_text(t("The next Send signs in from the start"))
                    .clicked()
                {
                    crate::auth::forget(&key);
                }
            });
        }
    }
    let mut follow = false;
    match auth {
        Auth::Inherit => match inherited {
            Some((from, a)) => {
                ui.horizontal_wrapped(|ui| {
                    ui.weak(tf("Uses {} from {}.", &[&label_of(a), &source_label(from)]));
                    // From a request only: a folder's or an environment's has edits of its
                    // own that going to where its parent's is set would leave behind.
                    let settings = match from {
                        Source::Folder(f) if f.contains('/') => t("Folder settings…"),
                        Source::Folder(_) => t("Collection settings…"),
                        Source::Environment(_) => t("Environment settings…"),
                        Source::Globals => t("Globals…"),
                    };
                    follow = !method.is_empty() && ui.link(settings).clicked();
                });
            }
            None => {
                ui.weak(t("Nothing above sets auth, so none is sent."));
            }
        },
        Auth::None => {
            ui.weak(t("Sent without credentials, whatever is set above."));
        }
        Auth::OAuth2(o) if o.grant == model::Grant::AuthorizationCode => {
            ui.weak(t(
                "Send opens your browser to sign in (with PKCE); the token is then reused until \
                 it expires or is rejected. Register the redirect URI with the provider; the \
                 client secret is only for confidential clients.",
            ));
        }
        Auth::OAuth2(o) if o.grant == model::Grant::Implicit => {
            ui.weak(t(
                "Send opens your browser to sign in; the provider hands the token straight back \
                 to this machine. It is reused until it expires or is rejected, then you sign in \
                 again (the implicit grant has no refresh tokens).",
            ));
        }
        Auth::OAuth2(_) => {
            ui.weak(t(
                "The token is fetched on Send and reused until it expires or is rejected.",
            ));
        }
        Auth::OAuth1(_) => {
            ui.weak(t(
                "Each Send is signed over its method, URL, query and form body with a fresh \
                 nonce and timestamp. Get the access token from the provider's sign-in flow \
                 first and paste it here.",
            ));
        }
        Auth::Jwt(_) => {
            ui.weak(t(
                "Signed on each Send and sent as Authorization: Bearer. Variables work in the \
                 payload ({{$timestamp}} for iat); keep the secret in a secret environment.",
            ));
        }
        Auth::AwsV4(_) => {
            ui.weak(t(
                "Each Send is signed over its URL, headers and body. A signature lasts 15 \
                 minutes, so a copied snippet stops working after that. A body streamed from a \
                 file is sent as UNSIGNED-PAYLOAD, which S3 accepts.",
            ));
        }
        Auth::Hawk(_) => {
            ui.weak(t(
                "Each Send is signed over its method, URL and host with a fresh nonce and \
                 timestamp; the payload hash adds the body and its content type. A body \
                 streamed from a file isn't hashed.",
            ));
        }
        Auth::EdgeGrid(_) => {
            ui.weak(t(
                "Each Send is signed over its method, URL, the headers to sign and a POST's \
                 body (up to max body) with a fresh nonce and timestamp. The tokens and host \
                 are in your .edgerc.",
            ));
        }
        Auth::Ntlm(_) => {
            ui.weak(t(
                "Send signs in with NTLMv2 over HTTP/1.1: a challenge and answer on one \
                 connection, so the body goes twice. Through a proxy only https:// URLs work \
                 (a plain HTTP proxy may switch connections), and servers that only offer \
                 Kerberos aren't supported.",
            ));
        }
        _ => {
            ui.weak(t(
                "Tip: use {{variables}} from a secret environment so credentials never reach git.",
            ));
        }
    }
    follow
}

/// Opens the links clicked in the window, in the browser as sign-in does: eframe opens
/// them only with its "links" feature, a crate more. Added by main, not the tests, whose
/// clicks mustn't open a browser.
pub struct OpenLinks;

impl egui::Plugin for OpenLinks {
    fn debug_name(&self) -> &'static str {
        "OpenLinks"
    }

    fn output_hook(&mut self, _: &egui::Context, output: &mut egui::FullOutput) {
        output.platform_output.commands.retain(|c| match c {
            egui::OutputCommand::OpenUrl(open) => {
                if let Err(e) = crate::auth::open_browser(&open.url) {
                    log::warn!("{e}");
                }
                false
            }
            _ => true,
        });
    }
}

fn docs_editor(ui: &mut egui::Ui, description: &mut String) {
    // One for every Docs tab, so reading through requests' docs stays reading.
    let key = egui::Id::new("docs-preview");
    let mut preview = ui.data(|d| d.get_temp(key)).unwrap_or(false);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add(egui::Button::new(t("Write")).selected(!preview))
            .clicked()
        {
            preview = false;
        }
        if ui
            .add(egui::Button::new(t("Preview")).selected(preview))
            .clicked()
        {
            preview = true;
        }
        ui.weak(t(
            "Markdown. A folder's right-click menu exports these docs as Markdown or OpenAPI.",
        ));
        // Offered, not shown in the box: grey text there read as docs already written.
        let template = t("## What it's for\n\n## When to use it\n\n## What comes back\n");
        if description.is_empty()
            && ui
                .button(t("Insert template"))
                .on_hover_text(template)
                .clicked()
        {
            description.push_str(template);
        }
    });
    ui.data_mut(|d| d.insert_temp(key, preview));
    if preview {
        if description.trim().is_empty() {
            ui.weak(t("Nothing written yet."));
        }
        egui::ScrollArea::vertical()
            .id_salt("docs-preview")
            .show(ui, |ui| {
                // One cache kept across frames: a fresh one installs egui's image loaders
                // again, each time logging a warning that none are enabled.
                // ponytail: a link to a #heading doesn't scroll there.
                let id = egui::Id::new("docs-preview-cache");
                let cache = ui.data_mut(|d| {
                    d.get_temp_mut_or_default::<Arc<Mutex<egui_commonmark::CommonMarkCache>>>(id)
                        .clone()
                });
                let cache = &mut cache.lock().unwrap();
                egui_commonmark::CommonMarkViewer::new().show(ui, cache, description);
            });
        return;
    }
    ui.add(
        egui::TextEdit::multiline(description)
            .desired_rows(fill_rows(ui, egui::TextStyle::Body))
            .desired_width(f32::INFINITY),
    );
}

/// True when a QoS was picked.
fn qos_box(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, qos: &mut u8) -> bool {
    let before = *qos;
    combo(id)
        .width(64.0)
        .selected_text(format!("QoS {qos}"))
        .show_ui(ui, |ui| {
            for q in 0..=2u8 {
                selectable_value(ui, qos, q, format!("QoS {q}"));
            }
        })
        .response
        .on_hover_text(t("0: at most once · 1: at least once · 2: exactly once"));
    *qos != before
}

/// True when an edit is complete (a box ticked, a QoS picked, a row removed, a filter
/// left): the moment a live connection should follow. Not every keystroke: "a/b" would
/// subscribe to "a" and "a/" on the way.
fn topics_editor(ui: &mut egui::Ui, topics: &mut Vec<model::Topic>, live: bool) -> bool {
    ui.weak(match live {
        true => t("Connected: a change is (un)subscribed as soon as you finish it."),
        false => t("Subscribed to on Connect. + matches one level, # everything below."),
    });
    let mut done = false;
    let mut remove = None;
    // Rows rather than a Grid: a grid cell is as wide as last frame's column, so the
    // filter never grew past its first few characters.
    for (i, t) in topics.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            done |= ui.checkbox(&mut t.enabled, "").changed();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, icon::TRASH, crate::i18n::t("Remove"), None)
                    .on_hover_text(crate::i18n::t("Remove"))
                    .clicked()
                {
                    remove = Some(i);
                }
                done |= qos_box(ui, ("topic-qos", i), &mut t.qos);
                done |= ui
                    .add(
                        egui::TextEdit::singleline(&mut t.filter)
                            .hint_text("sensors/+/temperature")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    )
                    .lost_focus();
            });
        });
    }
    if let Some(i) = remove {
        topics.remove(i);
        done = true;
    }
    if ui
        .add(icon_text(ui, icon::PLUS, t("Topic")).small())
        .clicked()
    {
        topics.push(model::Topic::default());
    }
    done
}

/// NATS's rows of the Subjects tab. First: a change is finished, for a live connection to
/// follow; second: the streams are asked for.
fn subjects_editor(
    ui: &mut egui::Ui,
    subjects: &mut Vec<model::NatsSubject>,
    live: bool,
) -> (bool, bool) {
    ui.weak(match live {
        true => t("Connected: a change is (un)subscribed as soon as you finish it."),
        false => t("Subscribed to on Connect. * matches one token, > everything after."),
    });
    let from = |f: model::NatsFrom| match f {
        model::NatsFrom::New => t("New messages"),
        model::NatsFrom::All => t("From the first"),
        model::NatsFrom::Last => t("The last one on"),
    };
    let mut done = false;
    let mut remove = None;
    // Rows rather than a Grid, as the topics are: a grid cell is last frame's width.
    for (i, s) in subjects.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            done |= ui.checkbox(&mut s.enabled, "").changed();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, icon::TRASH, crate::i18n::t("Remove"), None)
                    .on_hover_text(crate::i18n::t("Remove"))
                    .clicked()
                {
                    remove = Some(i);
                }
                // A stream is read from a place in it; a queue group is a plain
                // subscription's. The same width, so naming a stream moves nothing.
                if s.stream.trim().is_empty() {
                    done |= ui
                        .add(
                            egui::TextEdit::singleline(&mut s.queue)
                                .hint_text(crate::i18n::t("Queue group"))
                                .font(egui::TextStyle::Monospace)
                                .desired_width(140.0),
                        )
                        .on_hover_text(crate::i18n::t(
                            "Subscribers sharing a queue group get each message once between them",
                        ))
                        .lost_focus();
                } else {
                    let before = s.from;
                    combo(("nats-from", i))
                        .width(140.0 + 2.0 * ui.spacing().button_padding.x)
                        .selected_text(from(s.from))
                        .show_ui(ui, |ui| {
                            use model::NatsFrom::*;
                            for f in [New, All, Last] {
                                selectable_value(ui, &mut s.from, f, from(f));
                            }
                        });
                    done |= s.from != before;
                }
                done |= ui
                    .add(
                        egui::TextEdit::singleline(&mut s.stream)
                            .hint_text(crate::i18n::t("Stream (JetStream)"))
                            .font(egui::TextStyle::Monospace)
                            .desired_width(140.0),
                    )
                    .on_hover_text(crate::i18n::t(
                        "Reads what this stream has stored, in order; empty: a plain subscription",
                    ))
                    .lost_focus();
                done |= ui
                    .add(
                        egui::TextEdit::singleline(&mut s.subject)
                            .hint_text("orders.*.created")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    )
                    .lost_focus();
            });
        });
    }
    if let Some(i) = remove {
        subjects.remove(i);
        done = true;
    }
    let mut list = false;
    ui.horizontal(|ui| {
        if ui
            .add(icon_text(ui, icon::PLUS, t("Subject")).small())
            .clicked()
        {
            subjects.push(model::NatsSubject::default());
        }
        list = ui
            .add_enabled(live, icon_text(ui, icon::LIST, t("List streams")).small())
            .on_hover_text(t("Lists the server's streams in the log"))
            .on_disabled_hover_text(t("Connect first"))
            .clicked();
    });
    (done, list)
}

/// NATS's Key-value tab: one bucket of the live connection, read and written a key at a
/// time. Returns what was asked for; `resolve` fills in the variables.
fn kv_editor(
    ui: &mut egui::Ui,
    n: &mut model::Nats,
    live: bool,
    resolve: &dyn Fn(&str) -> String,
) -> Option<crate::nats::KvOp> {
    use crate::nats::KvOp;
    ui.weak(match live {
        true => t("Results go to the log, with the messages."),
        false => t("Connect first: these act on the live connection."),
    });
    egui::Grid::new("nats-kv").num_columns(2).show(ui, |ui| {
        let row = |ui: &mut egui::Ui, name: &str, text: &mut String, hint: &str| {
            ui.label(name);
            ui.add(
                egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(360.0),
            );
            ui.end_row();
        };
        row(ui, t("Bucket"), &mut n.bucket, "config");
        row(ui, t("Key"), &mut n.key, "feature.dark-mode");
        row(ui, t("Value"), &mut n.value, "");
    });
    let (bucket, key) = (!n.bucket.trim().is_empty(), !n.key.trim().is_empty());
    let mut op = None;
    ui.horizontal(|ui| {
        let button = |ui: &mut egui::Ui, on: bool, name: &str, hint: &str| {
            ui.add_enabled(live && on, egui::Button::new(name))
                .on_hover_text(hint)
                .clicked()
        };
        if button(
            ui,
            bucket && key,
            t("Get"),
            t("The key's value and revision"),
        ) {
            op = Some(KvOp::Get(resolve(n.key.trim())));
        }
        if button(
            ui,
            bucket && key,
            t("Put"),
            t("Stores the value under the key"),
        ) {
            // The value as typed: spaces around it may be meant.
            op = Some(KvOp::Put(resolve(n.key.trim()), resolve(&n.value)));
        }
        if button(
            ui,
            bucket && key,
            t("Delete"),
            t("Deletes the key; its history stays"),
        ) {
            op = Some(KvOp::Delete(resolve(n.key.trim())));
        }
        ui.separator();
        if button(ui, bucket, t("Keys"), t("Lists the bucket's keys")) {
            op = Some(KvOp::Keys);
        }
        let hint = t("Shows each change from now on; Key may be a pattern (app.>), empty: all");
        if button(ui, bucket, t("Watch"), hint) {
            op = Some(KvOp::Watch(resolve(n.key.trim())));
        }
        if button(
            ui,
            bucket,
            t("Stop watching"),
            t("Ends this bucket's watches"),
        ) {
            op = Some(KvOp::Unwatch);
        }
    });
    op
}

fn nats_settings(
    ui: &mut egui::Ui,
    n: &mut model::Nats,
    s: &mut model::Settings,
    inherited: &Inherited,
    default_timeout_secs: u64,
) {
    egui::Grid::new("nats-settings")
        .num_columns(3)
        .spacing([16.0, 10.0])
        .show(ui, |ui| {
            ui.label(t("Connection name"));
            ui.add(
                egui::TextEdit::singleline(&mut n.name)
                    .hint_text("apitool")
                    .desired_width(240.0),
            );
            grid_hint(ui, t("How the server's monitoring lists this client"));
            ui.end_row();

            ui.label(t("Credentials file"));
            // A cell of its own width: `horizontal` in a middle column takes all that's
            // left, and the hint beside it then wraps differently every frame.
            let (side, gap) = (button_height(ui), ui.spacing().item_spacing.x);
            let cell = egui::vec2(240.0 + 2.0 * ui.spacing().button_padding.x, side);
            let across = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(cell, across, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut n.creds)
                        .hint_text("~/.nkeys/creds/user.creds")
                        .font(egui::TextStyle::Monospace)
                        .desired_width(240.0 - side - gap),
                );
                browse(ui, &mut n.creds, &[("NATS credentials", &["creds"])], false);
            });
            grid_hint(ui, t("A .creds file: the user's JWT and NKey seed"));
            ui.end_row();

            ui.label(t("NKey seed"));
            ui.add_enabled(
                n.creds.trim().is_empty(),
                egui::TextEdit::singleline(&mut n.nkey)
                    .hint_text("SUAC…")
                    .password(true)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(240.0),
            );
            grid_hint(
                ui,
                t("Signs the server's challenge; the credentials file wins"),
            );
            ui.end_row();

            inherited_settings(ui, s, inherited, |ui, s, mark| {
                connection_rows(ui, s, "NATS", default_timeout_secs, mark)
            });
        });
    if reset_button(
        ui,
        n.with_default_connection() == *n && s.is_default(),
        inherited,
    ) {
        (*n, *s) = (n.with_default_connection(), Default::default());
    }
    ui.add_space(8.0);
    ui.weak(t("Username and password go in Auth (Basic), a token in Auth (Bearer). tls:// requires TLS, with the network settings' certificates; nats:// upgrades when the server asks. NATS connects directly: the proxy settings don't apply."));
}

fn mqtt_settings(
    ui: &mut egui::Ui,
    m: &mut model::Mqtt,
    s: &mut model::Settings,
    inherited: &Inherited,
    default_timeout_secs: u64,
) {
    egui::Grid::new("mqtt-settings")
        .num_columns(3)
        .spacing([16.0, 10.0])
        .show(ui, |ui| {
            ui.label(t("Version"));
            combo("mqtt-version")
                .width(80.0)
                .selected_text(if m.v5 { "5.0" } else { "3.1.1" })
                .show_ui(ui, |ui| {
                    selectable_value(ui, &mut m.v5, false, "3.1.1");
                    selectable_value(ui, &mut m.v5, true, "5.0");
                });
            grid_hint(
                ui,
                t("5.0 says why a broker refuses or hangs up, and has user properties"),
            );
            ui.end_row();

            ui.label(t("Client ID"));
            ui.add(
                egui::TextEdit::singleline(&mut m.client_id)
                    .hint_text(t("random"))
                    .desired_width(240.0),
            );
            grid_hint(
                ui,
                t("A broker drops the older of two connections with the same ID"),
            );
            ui.end_row();

            ui.label(t("Keep alive"));
            ui.add(
                egui::DragValue::new(&mut m.keep_alive_secs)
                    .range(0..=3600)
                    .suffix(" s"),
            );
            grid_hint(ui, t("0 sends no pings"));
            ui.end_row();

            check_row(ui, t("Clean session"), &mut m.clean_session);
            grid_hint(
                ui,
                t("Off: the broker keeps subscriptions and queued messages for this client ID"),
            );
            ui.end_row();

            ui.label(t("Last will"));
            // QoS and Retain under the topic, not beside it: the three in a line made
            // this column half as wide again as its other rows, and the grid wider than
            // a narrow pane, Retain out of reach.
            ui.vertical(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut m.will_topic)
                        .hint_text("devices/42/status")
                        .font(egui::TextStyle::Monospace)
                        .desired_width(240.0),
                );
                ui.horizontal(|ui| {
                    qos_box(ui, "will-qos", &mut m.will_qos);
                    ui.checkbox(&mut m.will_retain, t("Retain"));
                });
            });
            grid_hint(
                ui,
                t("The broker publishes it if the connection drops without a goodbye"),
            );
            ui.end_row();

            ui.label(t("Will message"));
            ui.add_enabled(
                !m.will_topic.trim().is_empty(),
                egui::TextEdit::singleline(&mut m.will_payload)
                    .hint_text("offline")
                    .desired_width(240.0),
            );
            ui.end_row();

            ui.label(t("Will content type"));
            ui.add_enabled_ui(!m.will_topic.trim().is_empty(), |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut m.will_content_type)
                            .hint_text("text/plain")
                            .desired_width(140.0),
                    );
                    ui.label(t("Expires after"));
                    ui.add(egui::DragValue::new(&mut m.will_expiry_secs).suffix(" s"));
                });
            });
            grid_hint(
                ui,
                t("MQTT 5.0. Expiry 0: the broker keeps it until it's delivered"),
            );
            ui.end_row();

            inherited_settings(ui, s, inherited, |ui, s, mark| {
                connection_rows(ui, s, "MQTT", default_timeout_secs, mark)
            });
        });
    // As every other kind's Settings tab has; topics and what to publish stay.
    let reset = m.with_default_connection();
    if reset_button(ui, s.is_default() && reset == *m, inherited) {
        (*m, *s) = (reset, model::Settings::default());
    }
    ui.add_space(8.0);
    ui.weak(t("Username and password go in Auth (Basic). ws:// and wss:// carry MQTT over WebSocket (path as the broker says, often /mqtt). mqtts:// and wss:// use the certificate settings in Network settings, and the connection goes through its proxy."));
}

/// MQTT 5's own publish properties, above the user properties.
fn publish_properties(ui: &mut egui::Ui, m: &mut model::Mqtt) {
    egui::Grid::new("mqtt-publish-properties")
        .num_columns(3)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            // `min_size`, not just `desired_width`: a Grid cell is as wide as its column
            // was last frame, the "0 s" below, which left these at 40 px.
            ui.label(t("Content type"));
            ui.add(
                egui::TextEdit::singleline(&mut m.content_type)
                    .hint_text("application/json")
                    .min_size(egui::vec2(240.0, 0.0)),
            );
            grid_hint(ui, t("What the payload is, for the receiver"));
            ui.end_row();

            ui.label(t("Response topic"));
            ui.add(
                egui::TextEdit::singleline(&mut m.response_topic)
                    .hint_text("replies/42")
                    .font(egui::TextStyle::Monospace)
                    .min_size(egui::vec2(240.0, 0.0)),
            );
            grid_hint(ui, t("Where the receiver should answer"));
            ui.end_row();

            ui.label(t("Expires after"));
            ui.add(egui::DragValue::new(&mut m.expiry_secs).suffix(" s"));
            grid_hint(ui, t("0: the broker keeps it until it's delivered"));
            ui.end_row();
        });
}

fn socketio_settings(
    ui: &mut egui::Ui,
    s: &mut model::SocketIo,
    settings: &mut model::Settings,
    inherited: &Inherited,
    default_timeout_secs: u64,
) {
    egui::Grid::new("socketio-settings")
        .num_columns(3)
        .spacing([16.0, 10.0])
        .show(ui, |ui| {
            ui.label(t("Handshake path"));
            // A grid column is as wide as last frame's widest cell: with only the version
            // box beside it, a desired width alone shrank the field to that box.
            ui.add(
                egui::TextEdit::singleline(&mut s.path)
                    .hint_text("/socket.io/")
                    .font(egui::TextStyle::Monospace)
                    .min_size(egui::vec2(240.0, 0.0)),
            );
            grid_hint(
                ui,
                t("Where the server mounts Socket.IO; the URL's path is still the namespace"),
            );
            ui.end_row();

            ui.label(t("Client version"));
            // v3 and v4 clients speak the same protocol (Engine.IO 4, Socket.IO 5).
            combo("socketio-version")
                .width(80.0)
                .selected_text(if s.v2 { "v2" } else { "v3, v4" })
                .show_ui(ui, |ui| {
                    selectable_value(ui, &mut s.v2, false, "v3, v4");
                    selectable_value(ui, &mut s.v2, true, "v2");
                });
            grid_hint(
                ui,
                match s.v2 {
                    true => t("Socket.IO 2.x servers"),
                    false => t("Socket.IO 3.x and 4.x servers"),
                },
            );
            ui.end_row();

            inherited_settings(ui, settings, inherited, |ui, s, mark| {
                connection_rows(ui, s, "SOCKETIO", default_timeout_secs, mark)
            });
        });
    if reset_button(ui, s.is_default() && settings.is_default(), inherited) {
        (*s, *settings) = Default::default();
    }
}

/// For a request, a folder or an environment ("*").
fn settings_editor(
    ui: &mut egui::Ui,
    s: &mut model::Settings,
    inherited: &Inherited,
    method: &str,
    default_timeout_secs: u64,
) {
    egui::Grid::new("settings")
        .num_columns(3)
        .spacing([16.0, 10.0])
        .show(ui, |ui| {
            inherited_settings(ui, s, inherited, |ui, s, mark| {
                connection_rows(ui, s, method, default_timeout_secs, mark)
            })
        });
    if reset_button(ui, s.is_default(), inherited) {
        *s = model::Settings::default();
    }
}

/// Settings `rows` editing `own` as the settings in effect, the inherited ones under
/// it: a value changed is set here. Each row's mark names the level above that set its
/// value, or, set here, goes back to that one (or the default).
fn inherited_settings(
    ui: &mut egui::Ui,
    own: &mut model::Settings,
    inherited: &Inherited,
    rows: impl FnOnce(&mut egui::Ui, &mut model::Settings, &mut Mark),
) {
    let mut before = inherited.settings.clone();
    before.overlay(own);
    let mut edited = before.clone();
    let mut unset: Vec<String> = Vec::new();
    {
        let own = &*own;
        let mut mark = |ui: &mut egui::Ui, fields: &[&str]| {
            let from = (fields.iter()).find_map(|f| inherited.settings_from.get(*f));
            if fields.iter().any(|f| own.owns(f)) {
                let back = match from {
                    Some(from) => tf("Set here. Use the value from {}", &[&source_label(from)]),
                    None => t("Set here. Reset to the default").to_owned(),
                };
                if icon_button(ui, icon::RESET, &back, None)
                    .on_hover_text(&back)
                    .clicked()
                {
                    unset.extend(fields.iter().map(|f| f.to_string()));
                }
            } else if let Some(from) = from {
                ui.weak(tf("from {}", &[&source_label(from)]));
            }
        };
        rows(ui, &mut edited, &mut mark);
    }
    for f in model::Settings::FIELDS {
        if !edited.same(&before, f) {
            own.set(&edited, f, &inherited.settings);
        }
    }
    for f in unset {
        own.unset(&f);
    }
}

/// Under a Settings tab; true when pressed. Greyed when there's nothing to reset. With
/// settings from above, what's set here goes and theirs apply.
fn reset_button(ui: &mut egui::Ui, default: bool, inherited: &Inherited) -> bool {
    ui.add_space(8.0);
    let label = match inherited.settings_from.is_empty() {
        true => t("Reset to defaults"),
        false => t("Use the inherited settings"),
    };
    (ui.add_enabled(!default, egui::Button::new(label))).clicked()
}

/// A settings grid's third column. Wrapped: a Grid doesn't wrap by itself, so a long
/// one ran past the pane's edge, which has no sideways scroll. With less than a few
/// words' width left it is a "…" that shows it on hover: wrapped there it was a column
/// of single words, its row a dozen lines tall and the rows after it out of view, and
/// cut short, three or four letters that said nothing.
fn grid_hint(ui: &mut egui::Ui, text: &str) -> egui::Response {
    match ui.available_width() < 120.0 {
        true => ui.weak("…").on_hover_text(text),
        false => ui.add(egui::Label::new(RichText::new(text).weak()).wrap()),
    }
}

/// The Settings tab's rows for how a `method` request connects, in a 3-column grid: each
/// kind gets what its client uses and no more.
/// `method` "*" has every kind's rows, for a folder or an environment. `mark` goes after
/// each row's name, with the fields the row edits.
fn connection_rows(
    ui: &mut egui::Ui,
    s: &mut model::Settings,
    method: &str,
    default_timeout_secs: u64,
    mark: &mut Mark,
) {
    use model::HttpVersion;
    let all = method == "*";
    let (sse, grpc, mqtt) = (method == "SSE", method == "GRPC", method == "MQTT");
    // A NATS connection has MQTT's rows less the message size, which its server sets.
    let nats = method == "NATS";
    let (sse, grpc, mqtt) = (all || sse, all || grpc, all || mqtt || nats);
    // A WebSocket handshake is HTTP/1.1, as gRPC is HTTP/2, whatever is picked.
    let ws = all || matches!(method, "WS" | "SOCKETIO");
    let http = all || !(sse || grpc || mqtt || ws);
    if http || sse {
        setting_label(ui, t("HTTP version"), &["http_version"], mark);
        let name = |v: HttpVersion| match v {
            HttpVersion::Auto => t("Auto"),
            HttpVersion::Http1 => "HTTP/1.1",
            HttpVersion::Http2 => "HTTP/2",
        };
        combo("http-version")
            .selected_text(name(s.http_version))
            .show_ui(ui, |ui| {
                for v in [HttpVersion::Auto, HttpVersion::Http1, HttpVersion::Http2] {
                    selectable_value(ui, &mut s.http_version, v, name(v));
                }
            });
        grid_hint(ui, t("Auto uses HTTP/2 when an https server offers it"));
        ui.end_row();

        let fields = &["follow_redirects"];
        setting_check(
            ui,
            t("Follow redirects"),
            &mut s.follow_redirects,
            fields,
            mark,
        );
        grid_hint(ui, t("Off shows the 3xx response itself"));
        ui.end_row();

        setting_label(ui, t("Maximum redirects"), &["max_redirects"], mark);
        ui.add_enabled(
            s.follow_redirects,
            egui::DragValue::new(&mut s.max_redirects).range(1..=50),
        );
        ui.end_row();
    }

    // apitool follows these redirects itself (`http::follow`), which a stream doesn't.
    if http {
        let follows = s.follow_redirects;
        setting_label(
            ui,
            t("Follow original HTTP method"),
            &["follow_original_method"],
            mark,
        );
        ui.add_enabled(
            follows,
            egui::Checkbox::new(&mut s.follow_original_method, ""),
        );
        grid_hint(ui, t("Keep the method and body on a 301, 302 or 303"));
        ui.end_row();

        setting_label(
            ui,
            t("Follow Authorization header"),
            &["follow_auth_header"],
            mark,
        );
        ui.add_enabled(follows, egui::Checkbox::new(&mut s.follow_auth_header, ""));
        grid_hint(ui, t("Keep it when a redirect goes to another host"));
        ui.end_row();

        setting_label(
            ui,
            t("Remove referer header on redirect"),
            &["remove_referer"],
            mark,
        );
        ui.add_enabled(follows, egui::Checkbox::new(&mut s.remove_referer, ""));
        grid_hint(ui, t("Don't tell the next host which URL redirected"));
        ui.end_row();
    }

    let fields = &["verify_tls"];
    setting_check(
        ui,
        t("Verify TLS certificate"),
        &mut s.verify_tls,
        fields,
        mark,
    );
    if s.verify_tls {
        grid_hint(
            ui,
            match all {
                true => t("Off accepts any certificate, for every request below"),
                false => t("Off accepts any certificate, for this request only"),
            },
        );
    } else {
        ui.colored_label(RED, t("Any server certificate is accepted"));
    }
    ui.end_row();

    if http || sse || ws {
        setting_check(ui, t("Cookie jar"), &mut s.cookies, &["cookies"], mark);
        grid_hint(
            ui,
            t("Send stored cookies and keep the ones the server sets"),
        );
        ui.end_row();
    }

    let (name, hint) = match method {
        "WS" | "SOCKETIO" => (
            t("Handshake timeout"),
            t("How long connecting may take; 0 uses the network settings' timeout"),
        ),
        "MQTT" | "NATS" => (
            t("Connect timeout"),
            t("How long connecting may take; 0 uses the network settings' timeout"),
        ),
        "SSE" => (
            t("Response timeout"),
            t("How long the server may take to start the stream; 0 waits as long as it takes"),
        ),
        "GRPC" => (
            t("Deadline"),
            t("The call fails past it; 0 uses the network settings' timeout, or none for a stream"),
        ),
        _ => (t("Timeout"), t("0 uses the network settings' timeout")),
    };
    setting_label(ui, name, &["timeout_ms"], mark);
    let default = match sse && !all {
        true => t("None").to_owned(),
        false => tf("Default ({} s)", &[&default_timeout_secs]),
    };
    ui.add(
        egui::DragValue::new(&mut s.timeout_ms)
            .range(0..=3_600_000)
            .speed(100)
            .custom_formatter(move |v, _| match v {
                0.0 => default.clone(),
                v => format!("{v} ms"),
            })
            .custom_parser(|t| t.trim().trim_end_matches("ms").trim().parse().ok()),
    );
    grid_hint(ui, hint);
    ui.end_row();

    // A connection that stays open, which a request/response or a gRPC call doesn't.
    if ws || sse || mqtt {
        setting_label(
            ui,
            t("Reconnection attempts"),
            &["reconnect_attempts"],
            mark,
        );
        ui.add(
            egui::DragValue::new(&mut s.reconnect_attempts)
                .range(0..=100)
                .custom_formatter(|v, _| match v {
                    0.0 => t("Never").to_owned(),
                    v => v.to_string(),
                }),
        );
        grid_hint(
            ui,
            t("In a row, when the connection ends without Disconnect"),
        );
        ui.end_row();

        setting_label(
            ui,
            t("Reconnection interval"),
            &["reconnect_interval_ms"],
            mark,
        );
        let default = tf("Default ({} s)", &[&(model::RECONNECT_EVERY_MS / 1000)]);
        ui.add_enabled(
            s.reconnect_attempts > 0,
            egui::DragValue::new(&mut s.reconnect_interval_ms)
                .range(0..=600_000)
                .speed(100)
                .custom_formatter(move |v, _| match v {
                    0.0 => default.clone(),
                    v => format!("{v} ms"),
                })
                .custom_parser(|t| t.trim().trim_end_matches("ms").trim().parse().ok()),
        );
        ui.end_row();
    }

    // MQTT's TLS is the network settings' as they are.
    if http || sse || ws || grpc {
        // Rarely needed, so below the ones that are.
        let fields = &["disable_tls12", "disable_tls13"];
        setting_label(ui, t("Disabled TLS versions"), fields, mark).on_hover_text(t(
            "apitool's TLS (rustls) has only TLS 1.2 and 1.3: SSL, TLS 1.0 and 1.1 are never offered and can't be turned on.",
        ));
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.disable_tls12, "TLS 1.2");
            ui.checkbox(&mut s.disable_tls13, "TLS 1.3");
        });
        if s.disable_tls12 && s.disable_tls13 {
            ui.colored_label(RED, t("No TLS version is left: https requests fail"));
        } else {
            grid_hint(ui, t("Only for servers that mishandle one of them"));
        }
        ui.end_row();

        setting_label(ui, t("Cipher suites"), &["ciphers"], mark);
        cipher_picker(ui, &mut s.ciphers);
        let unknown: Vec<&str> = (s.ciphers.iter())
            .filter(|c| net::cipher(c).is_none())
            .map(String::as_str)
            .collect();
        if unknown.is_empty() {
            grid_hint(
                ui,
                t("Offered in the order checked; none checked offers all"),
            );
        } else {
            let names = unknown.join(", ");
            ui.colored_label(ORANGE, tf("Not available here, skipped: {}", &[&names]));
        }
        ui.end_row();
    }

    // HTTP/2 headers can't be malformed the way HTTP/1.1's can.
    if http || sse || ws {
        let mut strict = !s.insecure_parser;
        let fields = &["insecure_parser"];
        if setting_check(
            ui,
            t("Enable strict HTTP parser"),
            &mut strict,
            fields,
            mark,
        )
        .changed()
        {
            s.insecure_parser = !strict;
        }
        grid_hint(ui, t("Off accepts responses with malformed headers"));
        ui.end_row();
    }

    if ws || grpc || (mqtt && !nats) {
        setting_label(ui, t("Maximum message size"), &["max_message_mb"], mark);
        let own = match method {
            "GRPC" => crate::http::MAX_BODY,
            "MQTT" => crate::mqtt::MAX_PACKET,
            _ => crate::stream::WS_MAX_MESSAGE,
        };
        // Each kind has its own; a folder's applies to all of them.
        let default = match all {
            true => t("Default").to_owned(),
            false => tf("Default ({} MB)", &[&(own >> 20)]),
        };
        // MQTT's own ceiling is 256 MB.
        ui.add(
            egui::DragValue::new(&mut s.max_message_mb)
                .range(0..=256)
                .custom_formatter(move |v, _| match v {
                    0.0 => default.clone(),
                    v => format!("{v} MB"),
                })
                .custom_parser(|t| t.trim().trim_end_matches("MB").trim().parse().ok()),
        );
        grid_hint(ui, t("A larger message received is an error"));
        ui.end_row();
    }

    if grpc {
        let fields = &["include_defaults"];
        setting_check(
            ui,
            t("Include default values"),
            &mut s.include_defaults,
            fields,
            mark,
        );
        grid_hint(
            ui,
            t("Show the fields proto3 leaves out at 0, \"\" or false"),
        );
        ui.end_row();

        setting_label(ui, t("TLS server name"), &["tls_server_name"], mark);
        ui.add(
            egui::TextEdit::singleline(&mut s.tls_server_name)
                .hint_text(t("The URL's host"))
                .desired_width(220.0),
        );
        grid_hint(
            ui,
            t(
                "https only: TLS and :authority use this name, as grpcurl's -authority, while the call still goes to the URL's address",
            ),
        );
        ui.end_row();

        setting_label(ui, t("Import paths"), &["import_paths"], mark);
        // Split on every line end, the last one too: a line just begun stays to type in.
        let mut paths = s.import_paths.join("\n");
        let typed = ui.add(
            egui::TextEdit::multiline(&mut paths)
                .hint_text(t("A folder a line"))
                .desired_rows(2)
                .desired_width(220.0),
        );
        if typed.changed() {
            s.import_paths = match paths.is_empty() {
                true => Vec::new(),
                false => paths.split('\n').map(str::to_owned).collect(),
            };
        }
        grid_hint(
            ui,
            t("Where the .proto's imports are looked for, after its own folder and the workspace"),
        );
        ui.end_row();
    }
}

/// The suites apitool has, checked in the order they're offered: checking one adds it at
/// the end. Names it doesn't have (from an import) are listed checked, to be removed.
fn cipher_picker(ui: &mut egui::Ui, ciphers: &mut Vec<String>) {
    let shown = match ciphers.len() {
        0 => t("All").to_owned(),
        n => tf("{} chosen", &[&n]),
    };
    let canonical = |c: &str| net::cipher(c).map(|c| c.0);
    // The order the list can't show.
    let order = ciphers.join("\n");
    let picker = combo("ciphers")
        .selected_text(shown)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            for (name, _) in net::ciphers() {
                let mut on = ciphers.iter().any(|c| canonical(c) == Some(name));
                if ui.checkbox(&mut on, name).changed() {
                    match on {
                        true => ciphers.push(name.to_owned()),
                        false => ciphers.retain(|c| canonical(c) != Some(name)),
                    }
                }
            }
            let mut gone = None;
            let unknown = (ciphers.iter().enumerate()).filter(|(_, c)| canonical(c).is_none());
            for (i, c) in unknown {
                if ui.checkbox(&mut true, c.as_str()).changed() {
                    gone = Some(i);
                }
            }
            if let Some(i) = gone {
                ciphers.remove(i);
            }
        });
    if !order.is_empty() {
        picker.response.on_hover_text(order);
    }
}

/// The empty response pane is where every reference app teaches its keys: it is the
/// biggest blank area, and it is in view exactly when nothing has been sent yet. There it
/// shows the everyday few and the key for the rest (`all` false), as Hoppscotch does: all
/// of them in two columns ran off a narrow pane.
/// What the whole list takes as two lists side by side.
const SHORTCUTS_WIDE: f32 = 720.0;

fn shortcut_list(ui: &mut egui::Ui, all: bool) {
    ui.add_space(12.0);
    let key = |k: &KeyboardShortcut| shortcut_label(ui.ctx(), k);
    // Named as Ctrl+K names them: "Sidebar" here and "Show or hide the sidebar" there
    // read as two things.
    let keyed = |i: usize| {
        let (keys, action) = KEYED_ACTIONS[i];
        let label = ACTIONS
            .iter()
            .find(|(_, a)| *a == action)
            .map_or("", |(l, _)| t(l));
        (label, key(&keys))
    };
    let first = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num1);
    let shift_alt = Modifiers::SHIFT.plus(Modifiers::ALT);
    let pair = |m: Modifiers| {
        let (up, down) = (
            KeyboardShortcut::new(m, Key::ArrowUp),
            KeyboardShortcut::new(m, Key::ArrowDown),
        );
        format!("{}  {}", key(&up), key(&down))
    };
    let (mods, k) = crate::codeedit::replace_key(ui.ctx());
    let replace = KeyboardShortcut::new(mods, k);
    let rows = [
        (t("Send request"), key(&SEND)),
        (t("Save changes"), key(&SAVE)),
        (t("Go to a request, folder or action"), key(&SWITCH)),
        (t("New request"), key(&NEW_REQUEST)),
        (t("Duplicate"), key(&DUPLICATE)),
        (t("Select the URL"), key(&FOCUS_URL)),
        (t("Find in the response"), key(&FIND)),
        (t("Close tab"), key(&CLOSE_TAB)),
        (t("Reopen closed tab"), key(&REOPEN_TAB)),
        (t("Next tab"), key(&NEXT_TAB)),
        (t("Previous tab"), key(&PREV_TAB)),
        (t("Go to tab 1–8, the last"), format!("{}…9", key(&first))),
        (t("Save as…"), key(&SAVE_AS)),
        (t("Send and download…"), key(&SEND_DOWNLOAD)),
        (t("Rename"), key(&RENAME)),
        (t("Code"), key(&CODE)),
        (t("Edit environment"), key(&EDIT_ENV)),
        keyed(0),
        keyed(1),
        keyed(2),
        keyed(3),
        keyed(5),
        (t("Larger text"), key(&ZOOM_IN)),
        (t("Smaller text"), key(&ZOOM_OUT)),
        (t("Default text size"), key(&ZOOM_RESET)),
        // In the code editors (bodies, scripts, queries), as in VS Code.
        (
            t("Editor: find, replace"),
            format!("{}  {}", key(&FIND), key(&replace)),
        ),
        (
            t("Editor: toggle comment"),
            key(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Slash)),
        ),
        (
            t("Editor: format"),
            key(&KeyboardShortcut::new(shift_alt, Key::F)),
        ),
        (t("Editor: move lines"), pair(Modifiers::ALT)),
        (t("Editor: copy lines"), pair(shift_alt)),
        (
            t("Editor: delete lines"),
            key(&KeyboardShortcut::new(SHIFT_COMMAND, Key::K)),
        ),
        (
            t("Editor: indent, outdent"),
            format!(
                "{}  {}",
                key(&KeyboardShortcut::new(
                    Modifiers::COMMAND,
                    Key::CloseBracket
                )),
                key(&KeyboardShortcut::new(Modifiers::COMMAND, Key::OpenBracket))
            ),
        ),
        keyed(4),
    ];
    let few: Vec<_> = rows[..7].iter().chain(rows.last()).cloned().collect();
    // Two lists side by side when there's room, one long one when there isn't: the
    // layout below doesn't put a grid on the next line by itself, and the two made the
    // dialog wider than a window 720 wide, its left edge and Close outside it.
    let (rows, per) = match all {
        true if ui.available_width() >= SHORTCUTS_WIDE => (&rows[..], rows.len().div_ceil(2)),
        true => (&rows[..], rows.len()),
        false => (&few[..], few.len()),
    };
    egui::ScrollArea::vertical().show(ui, |ui| {
        let layout = egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true);
        ui.with_layout(layout, |ui| {
            for (i, half) in rows.chunks(per).enumerate() {
                egui::Grid::new(("shortcuts", i))
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for (what, keys) in half {
                            ui.weak(*what);
                            ui.weak(RichText::new(keys).monospace());
                            ui.end_row();
                        }
                    });
                ui.add_space(32.0);
            }
        });
    });
}

const VARS_HINT: &str = n_(
    "Each row sets a variable from the response, before the scripts and Asserts run, so \
    they can use it. Key: the variable, e.g. token. Value: what to take, as in Asserts: \
    res.body.access_token, res.body.items[0].id, res.headers['x-request-id'], res.status. \
    It goes to the selected environment (the globals when there is none), as \
    pm.environment.set does. A row that fails or finds nothing shows up under Tests.",
);

const ASSERTS_HINT: &str = n_(
    "Key: what to check, e.g. res.status, res.body.items.length, \
    res.body[0].id, res.headers['content-type'], res.responseTime.\n\
    Value: an operator and what to compare with, e.g. eq 200, neq, gt 0, gte, lt 500, lte, \
    in 200,201, notIn, contains ok, notContains, length 3, matches ^ok, notMatches, \
    startsWith, endsWith, between 1,10, isEmpty, isNotEmpty, isNull, isUndefined, isDefined, \
    isTruthy, isFalsy, isJson, isNumber, isString, isBoolean, isArray; no operator is eq. \
    {{variables}} work. Each row shows up under Tests.",
);

const PRE_SNIPPETS: &[(&str, &str)] = &[
    (
        n_("Set a request header"),
        "pm.request.headers.upsert({ key: \"X-Request-Id\", value: Date.now() });\n",
    ),
    (
        n_("Set an environment variable"),
        "pm.environment.set(\"timestamp\", Date.now());\n",
    ),
    (
        n_("Log a variable"),
        "console.log(pm.environment.get(\"host\"));\n",
    ),
    (
        n_("Put a cookie in the jar"),
        "pm.cookies.jar().set(\"https://\" + pm.environment.get(\"host\"), \"session\", \"abc\");\n",
    ),
    (
        n_("Fetch a token first"),
        "pm.sendRequest({\n    url: pm.variables.replaceIn(\"{{baseUrl}}/token\"),\n    method: \"POST\",\n    body: { mode: \"raw\", raw: { id: pm.environment.get(\"clientId\") }, options: { raw: { language: \"json\" } } }\n}, function (err, res) {\n    if (err) throw err;\n    pm.environment.set(\"token\", res.json().token);\n});\n",
    ),
];

const POST_SNIPPETS: &[(&str, &str)] = &[
    (
        n_("Status code is 200"),
        "pm.test(\"Status code is 200\", function () {\n    pm.response.to.have.status(200);\n});\n",
    ),
    (
        n_("Response time is below 500 ms"),
        "pm.test(\"Response time is below 500 ms\", function () {\n    pm.expect(pm.response.responseTime).to.be.below(500);\n});\n",
    ),
    (
        n_("JSON body has a property"),
        "pm.test(\"Body has id\", function () {\n    const json = pm.response.json();\n    pm.expect(json).to.have.property(\"id\");\n});\n",
    ),
    (
        n_("Body matches a JSON schema"),
        "const schema = {\n    type: \"object\",\n    required: [\"id\"],\n    properties: {\n        id: { type: \"integer\" }\n    }\n};\npm.test(\"Body matches the schema\", function () {\n    pm.response.to.have.jsonSchema(schema);\n});\n",
    ),
    (
        n_("Header is present"),
        "pm.test(\"Content-Type is present\", function () {\n    pm.response.to.have.header(\"Content-Type\");\n});\n",
    ),
    (
        n_("Cookie is set"),
        "pm.test(\"Session cookie is set\", function () {\n    pm.expect(pm.cookies.has(\"session\")).to.be.true;\n});\n",
    ),
    (
        n_("Save a JSON value to the environment"),
        "pm.environment.set(\"token\", pm.response.json().token);\n",
    ),
];

/// The tabs a folder and an environment share, after their Variables.
fn scope_tabs(ui: &mut egui::Ui, tab: &mut FolderTab, scope: &Scope) {
    let rows = |list: &[KeyValue]| {
        (list.iter())
            .filter(|r| r.enabled && !r.key.is_empty())
            .count()
    };
    let scripts = !scope.pre_request.trim().is_empty() || !scope.tests.trim().is_empty();
    let settings = (model::Settings::FIELDS.iter()).any(|f| scope.settings.owns(f));
    let params = counted(rows(&scope.params), t("Params"));
    sub_tab(ui, tab, FolderTab::Params, params, false);
    let headers = counted(rows(&scope.headers), t("Headers"));
    sub_tab(ui, tab, FolderTab::Headers, headers, false);
    sub_tab(
        ui,
        tab,
        FolderTab::Auth,
        t("Auth").to_owned(),
        !scope.auth.is_unset(),
    );
    sub_tab(
        ui,
        tab,
        FolderTab::Scripts,
        t("Scripts").to_owned(),
        scripts,
    );
    sub_tab(
        ui,
        tab,
        FolderTab::Settings,
        t("Settings").to_owned(),
        settings,
    );
}

/// What a folder or an environment gives every request below it, on `tab` (not
/// Variables or Docs: those are their own). `parent` is what it gets from above.
#[allow(clippy::too_many_arguments)]
fn scope_editor(
    ui: &mut egui::Ui,
    id: &str,
    tab: FolderTab,
    scope: &mut Scope,
    parent: &Inherited,
    vars: &HashMap<String, String>,
    script_tab: &mut ScriptTab,
    default_timeout_secs: u64,
) {
    // Rows from above that this level doesn't replace (a row of the same name does).
    fn above<'a>(
        rows: &'a [(Source, KeyValue)],
        own: &[KeyValue],
        same: fn(&str, &str) -> bool,
    ) -> Vec<&'a (Source, KeyValue)> {
        let mine = |key: &str| own.iter().any(|o| same(o.key.trim(), key.trim()));
        rows.iter().filter(|(_, r)| !mine(&r.key)).collect()
    }
    match tab {
        FolderTab::Params => {
            kv_table(ui, &format!("{id}-params"), &mut scope.params, vars, true);
            let rows = above(&parent.params, &scope.params, |a, b| a == b);
            if let Some(row) = inherited_rows(ui, &rows) {
                scope.params.push(row);
            }
            ui.add_space(8.0);
            ui.weak(t(
                "Added to the query of every request below, unless it has a param of the \
                 same name. Not for gRPC or MQTT.",
            ));
        }
        FolderTab::Headers => {
            kv_table(ui, &format!("{id}-headers"), &mut scope.headers, vars, true);
            let rows = above(&parent.headers, &scope.headers, |a, b| {
                a.eq_ignore_ascii_case(b)
            });
            if let Some(row) = inherited_rows(ui, &rows) {
                scope.headers.push(row);
            }
            ui.add_space(8.0);
            ui.weak(t(
                "Sent with every request below, unless it has a header of the same name; an \
                 unchecked one keeps it out. Its auth's header and a form's Content-Type win \
                 too. Not for MQTT.",
            ));
        }
        FolderTab::Auth => {
            auth_editor(ui, &mut scope.auth, vars, parent.auth.as_ref(), "", id);
            ui.weak(t("Requests set to \"Inherit from parent\" use this."));
        }
        FolderTab::Scripts => scripts_editor(
            ui,
            script_tab,
            &mut scope.pre_request,
            &mut scope.tests,
            parent,
            // Its tests run on many responses, not the one shown.
            None,
            id,
        ),
        FolderTab::Settings => {
            ui.weak(t(
                "For every request below that doesn't set its own; each kind of request \
                 uses the ones that apply to it.",
            ));
            ui.add_space(6.0);
            settings_editor(ui, &mut scope.settings, parent, "*", default_timeout_secs);
        }
        FolderTab::Vars | FolderTab::Docs => {}
    }
}

/// For a request, a folder or an environment; `inherited` lists the scripts that run
/// first. `salt` as `auth_editor`'s.
fn scripts_editor(
    ui: &mut egui::Ui,
    tab: &mut ScriptTab,
    pre_request: &mut String,
    tests: &mut String,
    inherited: &Inherited,
    json_response: Option<&str>,
    salt: &str,
) {
    let mut insert: Option<String> = None;
    ui.horizontal(|ui| {
        let set = |s: &str| !s.trim().is_empty();
        segmented(ui, |ui| {
            sub_tab(ui, tab, ScriptTab::Pre, t("Pre-request"), set(pre_request));
            sub_tab(ui, tab, ScriptTab::Post, t("Post-response"), set(tests));
        });
        ui.separator();
        let (snippets, template, empty) = match tab {
            ScriptTab::Pre => (
                PRE_SNIPPETS,
                t("// Runs before the request is sent.\n// pm.request, pm.environment, pm.variables, console.log"),
                pre_request.is_empty(),
            ),
            ScriptTab::Post => (
                POST_SNIPPETS,
                t("// Runs after the response arrives.\n// pm.test(name, fn), pm.expect(...), pm.response.json()"),
                tests.is_empty(),
            ),
        };
        // Offered, not shown in the box: grey text there read as a script already set.
        if empty && ui.button(t("Insert template")).on_hover_text(template).clicked() {
            insert = Some(format!("{template}\n"));
        }
        let button = icon_button(ui, icon::BRACES, t("Snippets"), None).on_hover_text(t("Snippets"));
        egui::Popup::menu(&button).show(|ui| {
            for (name, code) in snippets {
                if ui.button(t(name)).clicked() {
                    insert = Some((*code).to_owned());
                    ui.close();
                }
            }
            // Seeds a contract test from what came back: later sends fail when the shape
            // changes.
            if *tab == ScriptTab::Post
                && let Some(body) = json_response
            {
                ui.separator();
                if ui.button(t("Response matches its schema")).clicked() {
                    insert = Some(schema_snippet(body));
                    ui.close();
                }
            }
        });
        // Nothing to pick: a script that isn't JavaScript runs as TypeScript.
        // Cut short when the row has no room for it, not run past the pane's edge.
        ui.add(egui::Label::new(RichText::new("JavaScript · TypeScript").weak()).truncate())
            .on_hover_text(t("TypeScript's types are stripped before it runs; they aren't checked."));
    });
    let above = match tab {
        ScriptTab::Pre => &inherited.pre_request,
        ScriptTab::Post => &inherited.tests,
    };
    if !above.is_empty() {
        let from: Vec<String> = above.iter().map(|(f, _)| source_label(f)).collect();
        ui.weak(tf("These run first: {}", &[&from.join(", ")]));
    }
    let (text, id) = match tab {
        ScriptTab::Pre => (pre_request, "pre-request-script"),
        ScriptTab::Post => (tests, "tests-script"),
    };
    if let Some(code) = insert {
        if !text.is_empty() {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
        }
        text.push_str(&code);
    }
    // A pasted library (lodash, moment) can be past MAX_EDIT.
    let id = match salt {
        "" => egui::Id::new(id),
        salt => egui::Id::new((salt, id)),
    };
    if crate::varedit::too_big(ui, id, text).is_some() {
        return;
    }
    crate::codeedit::before(ui, id, text, Some(Lang::JavaScript));
    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
        let text = buf.as_str();
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let marks = crate::codeedit::found(ui.ctx(), id, text);
        let looks = crate::syntax::looks(ui.visuals());
        let key = (text, &marks, &font, wrap_width.to_bits(), looks);
        crate::syntax::cached(ui, key, || {
            let mut colors = vec![ui.visuals().text_color(); text.len()];
            crate::syntax::paint(&mut colors, text, Lang::JavaScript, ui.visuals());
            let mut job = crate::syntax::job(text, &colors, &font);
            if let Some(marks) = &marks {
                crate::codeedit::mark(&mut job, ui, marks);
            }
            job.wrap.max_width = wrap_width;
            job
        })
    };
    let output = egui::TextEdit::multiline(text)
        .id(id)
        .code_editor()
        .layouter(&mut layouter)
        .desired_rows(fill_rows(ui, egui::TextStyle::Monospace))
        .desired_width(f32::INFINITY)
        .show(ui);
    crate::codeedit::after(ui, id, text, &output);
}

const GREEN: Color32 = Color32::from_rgb(40, 150, 70);

/// How long a status message stays: long enough to read twice.
const STATUS_FADE: Duration = Duration::from_secs(8);

/// How long after the user did something unsaved edits are written for the next start.
const KEEP_DRAFTS: Duration = Duration::from_secs(2);
const DRAFTS_SLACK: Duration = Duration::from_millis(500);

/// Enter meant for a dialog's OK: pressed in a single-line field (which lets go of focus on
/// Enter) or with nothing focused. A multi-line editor or a focused button keeps it. Call
/// after the dialog's fields are drawn. Consumed, so a dialog opened by this one (New
/// environment → its editor) doesn't take the same press as its own OK.
fn enter_pressed(ui: &egui::Ui) -> bool {
    ui.memory(|m| m.focused().is_none())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
}

fn escape_pressed(ui: &egui::Ui) -> bool {
    ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
}

/// The button Enter presses, filled so it's clear which one that is.
/// Beautify as the wand it is in every editor's row, named by its tooltip.
fn beautify(ui: &mut egui::Ui) -> egui::Response {
    icon_button(ui, icon::WAND, t("Beautify"), None).on_hover_text(t("Beautify"))
}

fn minify(ui: &mut egui::Ui) -> egui::Response {
    icon_button(ui, icon::MINIFY, t("Minify"), None).on_hover_text(t("Minify"))
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
        .fill(Color32::from_rgb(40, 110, 200))
}

/// Returns an error to show, and whether to ask the server for its methods (reflection).
fn grpc_bar(
    ui: &mut egui::Ui,
    req: &mut Request,
    source: &str,
    methods: &mut Rpcs,
) -> (Option<String>, bool) {
    let (mut error, mut ask) = (None, false);
    let reflection = source.starts_with(crate::grpc::REFLECTION);
    // Wrapped: the note at its end is a sentence, and in one line it ran past a narrow
    // pane's edge and widened the pane, the tabs and tables under it cut off with it.
    ui.horizontal_wrapped(|ui| {
        ui.label(t("Proto"));
        // A path's room grows with the pane, the rest is hover. Empty asks the server, as
        // the note beside says: the hint only shows what goes here.
        let field = ui.add(
            egui::TextEdit::singleline(&mut req.proto)
                .hint_text("protos/service.proto")
                .desired_width((ui.available_width() * 0.35).max(200.0)),
        );
        if !req.proto.is_empty() {
            field.on_hover_text(&req.proto);
        }
        browse(
            ui,
            &mut req.proto,
            &[("Protocol Buffers", &["proto"])],
            false,
        );
        let reload = icon_button(ui, icon::REFRESH, t("Reload"), None)
            .on_hover_text(match reflection {
                true => t("Ask the server for its methods (gRPC reflection)"),
                false => t("Reload .proto"),
            })
            .clicked();
        ask = reload && reflection;
        if reload || methods.as_ref().is_none_or(|(p, _)| p != source) {
            *methods = Some((source.to_owned(), crate::grpc::methods(source)));
        }
        let Some((_, list)) = methods else { return };
        match list {
            Ok(list) => {
                let shown = if req.rpc.is_empty() {
                    t("Select method")
                } else {
                    &req.rpc
                };
                combo("rpc")
                    .selected_text(shown)
                    .width((ui.available_width() - 110.0).max(160.0))
                    .show_ui(ui, |ui| {
                        for m in list.iter() {
                            let kind = match (m.client_streaming, m.server_streaming) {
                                (false, false) => "",
                                (false, true) => t("  · server stream"),
                                (true, false) => t("  · client stream"),
                                (true, true) => t("  · bidi stream"),
                            };
                            let label = format!("{}{kind}", m.name);
                            selectable_value(ui, &mut req.rpc, m.name.clone(), label);
                        }
                    });
                let fill = ui.add_enabled_ui(!req.rpc.is_empty(), |ui| {
                    icon_button(ui, icon::DICE, t("Fill body"), None)
                });
                let hint = t("Replace the body with a request message, each field a random value of its type");
                if (fill.inner)
                    .on_hover_text(format!("{}\n{hint}", t("Fill body")))
                    .clicked()
                {
                    match crate::grpc::template(source, &req.rpc) {
                        Ok(text) => req.body = Body::Json { text },
                        Err(e) => error = Some(e),
                    }
                }
            }
            Err(e) if reflection => {
                ui.weak(e.as_str());
            }
            Err(e) => {
                ui.colored_label(RED, e.lines().next().unwrap_or_default())
                    .on_hover_text(e.as_str());
            }
        }
    });
    (error, ask)
}

/// Whether Start, and whether Close, was pressed.
fn load_ui(ui: &mut egui::Ui, view: &mut LoadView) -> (bool, bool) {
    let running = view
        .stats
        .as_ref()
        .is_some_and(|s| s.lock().unwrap().finished.is_none());
    let (mut start, mut close) = (false, false);
    ui.horizontal(|ui| {
        ui.strong(t("Load test"));
        ui.separator();
        ui.add_enabled_ui(!running, |ui| {
            ui.label(t("Virtual users"));
            ui.add(egui::DragValue::new(&mut view.vus).range(1..=500));
            ui.label(t("Duration (s)"));
            ui.add(egui::DragValue::new(&mut view.secs).range(1..=3600));
        });
        if running {
            if ui.add(icon_text(ui, icon::STOP, t("Stop"))).clicked()
                && let Some(a) = view.abort.take()
            {
                a.abort();
                if let Some(s) = &view.stats {
                    let mut s = s.lock().unwrap();
                    s.finished = Some(s.started.elapsed());
                }
            }
        } else {
            start = ui.add(icon_text(ui, icon::PLAY, t("Start"))).clicked();
        }
        // Its own ×, as the Code panel has: the gauge icon that opened it was the only
        // way back to the response.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = icon_button(ui, icon::X, t("Close"), None)
                .on_hover_text(t("Close the load test"))
                .clicked();
        });
    });
    ui.weak(t(
        "Sends the current draft (variables resolved once). Scripts are skipped.",
    ));
    ui.separator();
    let Some(stats) = &view.stats else {
        return (start, close);
    };
    let s = stats.lock().unwrap();
    let elapsed = s.elapsed().as_secs_f64();
    if running {
        ui.add(egui::ProgressBar::new((elapsed / view.secs as f64) as f32).show_percentage());
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    let errors = s.error_count();
    egui::Grid::new("load-stats").striped(true).show(ui, |ui| {
        let mut row = |k: &str, v: String| {
            ui.label(k);
            ui.monospace(v);
            ui.end_row();
        };
        row(t("Requests"), s.count.to_string());
        row(
            t("Throughput"),
            format!("{:.1} req/s", s.count as f64 / elapsed.max(0.001)),
        );
        let pct = if s.count > 0 {
            errors as f64 * 100.0 / s.count as f64
        } else {
            0.0
        };
        row(t("Errors"), format!("{errors} ({pct:.1}%)"));
        if s.count > 0 {
            row(
                t("Mean"),
                format!("{:.1} ms", s.sum_us as f64 / s.count as f64 / 1000.0),
            );
            for p in [50.0, 90.0, 95.0, 99.0] {
                row(&format!("p{p}"), format!("{:.1} ms", s.percentile_ms(p)));
            }
            row(t("Max"), format!("{:.1} ms", s.max_us as f64 / 1000.0));
        }
    });
    if !s.statuses.is_empty() {
        ui.add_space(6.0);
        ui.strong(t("Status codes"));
        for (code, n) in &s.statuses {
            ui.horizontal(|ui| {
                ui.colored_label(status_color(*code), code.to_string());
                ui.monospace(n.to_string());
            });
        }
    }
    if !s.errors.is_empty() {
        ui.add_space(6.0);
        ui.strong(t("Errors"));
        for (msg, n) in &s.errors {
            ui.horizontal(|ui| {
                ui.monospace(n.to_string());
                ui.colored_label(RED, msg.lines().next().unwrap_or_default())
                    .on_hover_text(msg.as_str());
            });
        }
    }
    (start, close)
}

/// A code block as docs show one, its copy icon in the corner: true when that was clicked.
fn code_block(ui: &mut egui::Ui, code: &str) -> bool {
    let copy = egui::Frame::new()
        .fill(ui.visuals().code_bg_color)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let width = ui.available_width() - button_height(ui) - gap;
                ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
                    ui.set_width(width);
                    ui.add(egui::Label::new(RichText::new(code).monospace()).wrap());
                });
                icon_button(ui, icon::COPY, t("Copy"), None)
                    .on_hover_text(t("Copy"))
                    .clicked()
            })
            .inner
        });
    copy.inner
}

/// How to have apps trust the capture's CA, a tab per system or kind of app; true when a
/// command was copied.
fn trust_ui(ui: &mut egui::Ui, tab: &mut usize, file: Option<&str>, port: u16, lan: &str) -> bool {
    let tabs = [
        "macOS",
        "Windows",
        "Linux, WSL",
        "Firefox",
        t("Command line"),
        t("Phones"),
    ];
    ui.horizontal(|ui| {
        for (i, name) in tabs.into_iter().enumerate() {
            selectable_value(ui, tab, i, name);
        }
    });
    if file.is_none() {
        ui.weak(t(
            "Save it with Export CA certificate… first: the commands then name the file.",
        ));
    }
    let file = file.unwrap_or("apitool-capture-ca.crt");
    let mut copied = false;
    for (text, code) in trust_steps(*tab, file, port, lan, cfg!(windows)) {
        ui.label(text);
        if let Some(code) = code
            && code_block(ui, &code)
        {
            ui.ctx().copy_text(code);
            copied = true;
        }
    }
    ui.weak(t(
        "apitool's own requests trust it once the system does, or as the Extra CA bundle in Settings › Network (empty that field to take it back).",
    ));
    copied
}

/// The capture's rules, edited in place, a row each; true when one changed.
fn rules_ui(ui: &mut egui::Ui, rules: &mut Vec<crate::capture::Rule>) -> bool {
    use crate::capture::Act;
    let kinds = [
        (t("Map Local"), Act::MapLocal(String::new())),
        (t("Map Remote"), Act::MapRemote(String::new())),
        (
            t("Request header"),
            Act::RequestHeader(String::new(), String::new()),
        ),
        (
            t("Response header"),
            Act::ResponseHeader(String::new(), String::new()),
        ),
        (
            t("Throttle"),
            Act::Throttle {
                delay_ms: 500,
                kib_per_s: 0,
            },
        ),
        (
            t("Breakpoint"),
            Act::Breakpoint {
                request: true,
                response: true,
            },
        ),
    ];
    let kind = |act: &Act| std::mem::discriminant(act);
    let (mut changed, mut gone) = (false, None);
    // A row each, the URL and the kind at fixed widths so the rows line up: a Grid
    // re-measured itself every frame here and never stopped repainting.
    for (i, rule) in rules.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let on = ui.checkbox(&mut rule.on, "").on_hover_text(t("On"));
            let url = egui::TextEdit::singleline(&mut rule.url)
                .hint_text(t("URL, * for any part"))
                .desired_width(220.0);
            changed |= on.changed() | ui.add(url).changed();
            let shown = (kinds.iter()).find(|(_, a)| kind(a) == kind(&rule.act));
            combo(("capture-rule-kind", i))
                .selected_text(shown.map_or("", |(label, _)| *label))
                .width(140.0)
                .show_ui(ui, |ui| {
                    for (label, act) in &kinds {
                        let current = kind(act) == kind(&rule.act);
                        if selectable_label(ui, current, *label).clicked() && !current {
                            (rule.act, changed) = (act.clone(), true);
                        }
                    }
                });
            let text = |ui: &mut egui::Ui, value: &mut String, hint: &str, width| {
                let edit = egui::TextEdit::singleline(value).hint_text(hint);
                ui.add(edit.desired_width(width)).changed()
            };
            changed |= match &mut rule.act {
                Act::MapLocal(path) => {
                    text(ui, path, t("File to answer with"), 220.0) | browse(ui, path, &[], false)
                }
                Act::MapRemote(to) => text(ui, to, "http://localhost:3000", 220.0),
                Act::RequestHeader(name, value) | Act::ResponseHeader(name, value) => {
                    text(ui, name, t("Name"), 120.0)
                        | text(ui, value, t("Value (empty: removed)"), 160.0)
                }
                Act::Throttle {
                    delay_ms,
                    kib_per_s,
                } => {
                    let delay = egui::DragValue::new(delay_ms).suffix(" ms");
                    let rate = egui::DragValue::new(kib_per_s).suffix(" KiB/s");
                    let delay =
                        (ui.add(delay.range(0..=60_000))).on_hover_text(t("Held before going on"));
                    let rate = (ui.add(rate.range(0..=1_000_000)))
                        .on_hover_text(t("The answer at most this fast; 0, as fast as it comes"));
                    delay.changed() | rate.changed()
                }
                Act::Breakpoint { request, response } => {
                    ui.checkbox(request, t("Request")).changed()
                        | ui.checkbox(response, t("Response")).changed()
                }
            };
            if icon_button(ui, icon::TRASH, t("Delete"), None)
                .on_hover_text(t("Delete"))
                .clicked()
            {
                gone = Some(i);
            }
        });
    }
    if let Some(i) = gone {
        rules.remove(i);
        changed = true;
    }
    if icon_button(ui, icon::PLUS, t("Add rule"), None)
        .on_hover_text(t("Add rule"))
        .clicked()
    {
        rules.push(crate::capture::Rule {
            on: true,
            url: String::new(),
            act: Act::MapLocal(String::new()),
        });
        changed = true;
    }
    changed
}

/// The OS's connections, a row each, by process, as Sniffnet lists them. A listener, with no
/// other end, is dimmed so the live ones stand out.
fn conns_list(ui: &mut egui::Ui, table: &crate::conns::Table, filter: &str) {
    let list = match &table.list {
        None => {
            ui.spinner();
            return;
        }
        Some(Err(e)) => {
            ui.colored_label(RED, e.as_str());
            return;
        }
        Some(Ok(list)) => list,
    };
    #[cfg(unix)]
    ui.weak(t("Only your own processes show: the others' need root."));
    let needle = filter.trim().to_lowercase();
    let hits: Vec<_> = (list.iter())
        .filter(|c| {
            let fields = [&c.process, &c.proto, &c.local, &c.remote, &c.state];
            needle.is_empty()
                || c.pid.to_string() == needle
                || fields.iter().any(|f| f.to_lowercase().contains(&needle))
        })
        .collect();
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show_rows(ui, row_h, hits.len(), |ui, rows| {
            for c in &hits[rows] {
                let arrow = if c.remote.is_empty() { " " } else { "→" };
                let line = format!(
                    "{:<24.24} {:>6}  {:<3}  {:<28} {arrow} {:<28} {}",
                    c.process, c.pid, c.proto, c.local, c.remote, c.state
                );
                let text = RichText::new(line).monospace();
                let text = if c.remote.is_empty() {
                    text.weak()
                } else {
                    text
                };
                ui.horizontal(|ui| {
                    ui.set_height(row_h);
                    ui.add(egui::Label::new(text).truncate());
                });
            }
        });
}

/// The capture's flows, newest at the bottom as they come, and the one picked under them,
/// whole. Returns a request to open from it, and a name for it.
fn flow_list(
    ui: &mut egui::Ui,
    list: &[crate::capture::Flow],
    filter: &str,
    picked: &mut Option<u64>,
    shown_as: &mut BytesView,
) -> Option<(String, Request)> {
    let needle = filter.trim().to_lowercase();
    let hits: Vec<_> = (list.iter())
        .filter(|f| {
            needle.is_empty()
                || f.url.to_lowercase().contains(&needle)
                || flow_method(f).eq_ignore_ascii_case(&needle)
        })
        .collect();
    let shown = picked.and_then(|id| list.iter().find(|f| f.id == id));
    if shown.is_none() {
        *picked = None;
    }
    let (mut open_as, mut close, mut listed) = (None, false, true);
    if let Some(f) = shown {
        listed = under_list(ui, "capture-detail", 220.0, |ui| {
            let text = flow_text(f, *shown_as);
            ui.horizontal(|ui| {
                    let open = (ui.add_enabled_ui(!f.tunnel(), |ui| {
                        icon_button(ui, icon::FILE_PLUS, t("Open as request"), None)
                    }))
                    .inner;
                    let open = (open.on_hover_text(t(
                        "A new request from what was sent, its answer saved as an example",
                    )))
                    .on_disabled_hover_text(t("A tunnel has no request to open"));
                    if open.clicked() {
                        open_as = captured_request(f);
                    }
                    if icon_button(ui, icon::COPY, t("Copy"), None)
                        .on_hover_text(t("Copy"))
                        .clicked()
                    {
                        ui.ctx().copy_text(text.clone());
                    }
                    ui.separator();
                    let views = [
                        (BytesView::Auto, t("Auto")),
                        (BytesView::Text, t("Text")),
                        (BytesView::Hex, "Hex"),
                        (BytesView::Base64, "Base64"),
                    ];
                    for (view, label) in views {
                        let hint = match view {
                            BytesView::Auto => t(
                                "gRPC and protobuf as their fields, text as it is, anything else as a hex dump",
                            ),
                            _ => t("How bodies and WebSocket messages show"),
                        };
                        selectable_value(ui, shown_as, view, label).on_hover_text(hint);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = icon_button(ui, icon::X, t("Close"), None)
                            .on_hover_text(t("Close"))
                            .clicked();
                    });
                });
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    let text = RichText::new(text).monospace();
                    ui.add(egui::Label::new(text).selectable(true).wrap());
                });
        });
    }
    if close {
        *picked = None;
    }
    if !listed {
        return open_as;
    }
    if list.is_empty() {
        ui.weak(t("Nothing captured yet."));
        return open_as;
    }
    // Only the rows in view laid out, as the stream log: a busy app sends thousands.
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .min_scrolled_height(LIST_LEAST)
        .stick_to_bottom(true)
        .show_rows(ui, row_h, hits.len(), |ui, rows| {
            // As the response body's rows: no taller than `row_h`.
            ui.spacing_mut().interact_size.y = row_h;
            for f in &hits[rows] {
                ui.horizontal(|ui| {
                    ui.set_height(row_h);
                    ui.weak(RichText::new(clock(f.at, *UTC_OFFSET)).monospace());
                    method_badge(ui, flow_method(f), 7);
                    let (status, color) = match (f.status, &f.error) {
                        (_, Some(_)) => ("ERR".to_owned(), RED),
                        (Some(s), None) => (s.to_string(), status_color(s)),
                        (None, None) => ("…".to_owned(), Color32::GRAY),
                    };
                    ui.label(
                        RichText::new(format!("{status:<3}"))
                            .monospace()
                            .color(color),
                    );
                    // Room for it on every row, so the columns line up.
                    let changed = !f.applied.is_empty();
                    let mark = dot(
                        ui,
                        if changed {
                            ORANGE
                        } else {
                            Color32::TRANSPARENT
                        },
                    );
                    if changed {
                        let text: Vec<_> = f.applied.iter().map(applied_text).collect();
                        mark.on_hover_text(text.join("\n"));
                    }
                    let took = f
                        .elapsed
                        .map_or("…".to_owned(), |e| format!("{} ms", e.as_millis()));
                    let size = human_size(f.response.size as usize);
                    ui.weak(RichText::new(format!("{took:>8} {size:>9}")).monospace());
                    let mut url = RichText::new(&f.url).monospace();
                    if *picked == Some(f.id) {
                        url = url.background_color(ui.visuals().selection.bg_fill);
                    }
                    let url = egui::Label::new(url).truncate().sense(egui::Sense::click());
                    if ui.add(url).clicked() {
                        *picked = (*picked != Some(f.id)).then_some(f.id);
                    }
                });
            }
        });
    open_as
}

/// Where the capture listens, the same in its pane and the status bar: on every interface
/// once other devices are let in, though this machine's apps still use 127.0.0.1.
fn listening_on(view: Option<&CaptureView>, addr: std::net::SocketAddr) -> String {
    match view.is_some_and(|v| v.open) {
        true => format!("0.0.0.0:{}", addr.port()),
        false => addr.to_string(),
    }
}

/// In a wrapped row, before a combo box `width` wide: it is a row of its own inside, and
/// those stay on the line they start on and run past its end. Goes to the next line when
/// this one hasn't the room.
fn wrap_before(ui: &mut egui::Ui, width: f32) {
    if ui.available_width() < width {
        ui.end_row();
    }
}

/// A dialog's width: what it asks for, or what the window has room for.
fn dialog_width(ui: &egui::Ui, wanted: f32) -> f32 {
    wanted.min(ui.ctx().content_rect().width() - 2.0 * DIALOG_MARGIN)
}

/// `modal` shown no taller than the window: in a shorter one it scrolls as a whole. In
/// the smallest window (720 x 480) the shortcut list was wider than the window: its edges
/// were outside it, Close with them. A dialog with tabs or a long list scrolls only that
/// instead ([`body_room`]).
fn fitted<R>(
    ctx: &egui::Context,
    modal: egui::Modal,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::ModalResponse<R> {
    let room = ctx.content_rect().height() - 2.0 * DIALOG_MARGIN;
    modal.show(ctx, |ui| {
        // The least too: a scroll area takes no more than the height it is offered, and a
        // centred dialog is offered what it had the frame before, so it stayed short of
        // the window by a third.
        let scroll = egui::ScrollArea::vertical().max_height(room);
        scroll.min_scrolled_height(room).show(ui, add).inner
    })
}

/// How tall a dialog's body may be for the dialog to fit the window: the window's
/// height less the dialog's frame, what is drawn above the body, and its footer as tall
/// as the frame before ([`footer_ends`]).
fn body_room(ui: &egui::Ui, id: egui::Id) -> f32 {
    let footer = ui.data(|d| d.get_temp::<f32>(id.with("footer")));
    let frame = egui::Frame::popup(ui.style()).total_margin().sum().y;
    let above = ui.cursor().top() - ui.min_rect().top();
    let window = ui.ctx().content_rect().height() - 2.0 * DIALOG_MARGIN;
    (window - frame - above - footer.unwrap_or(0.0)).max(LIST_LEAST)
}

/// Keeps the height of the footer begun at `top` for [`body_room`]. A frame drawn with
/// another one is drawn again, so no frame shows the dialog taller than the window.
fn footer_ends(ui: &egui::Ui, id: egui::Id, top: f32) {
    let (height, key) = (ui.min_rect().bottom() - top, id.with("footer"));
    let before = ui.data(|d| d.get_temp::<f32>(key));
    if before.is_none_or(|b| (b - height).abs() > 0.5) {
        ui.data_mut(|d| d.insert_temp(key, height));
        ui.ctx().request_discard("a dialog's footer measured");
    }
}

/// Where an opened item of a list shows: in a panel under the list, dragged to size, when
/// the pane has the height for both; in the list's place when it hasn't. The panel used to
/// take what height there was, and the list, which a scroll area never makes shorter than
/// its least, was drawn on over it. Returns whether the list has its place.
fn under_list(
    ui: &mut egui::Ui,
    id: &'static str,
    default: f32,
    add: impl FnOnce(&mut egui::Ui),
) -> bool {
    let room = ui.available_height();
    if room < DETAIL_LEAST + LIST_LEAST {
        add(ui);
        return false;
    }
    let panel = egui::Panel::bottom(id)
        .resizable(true)
        .default_size(default)
        .size_range(DETAIL_LEAST..=room - LIST_LEAST);
    held(ui, id, panel, add);
    true
}

/// `panel` at the size it was last dragged to, as far as the room allows, and at its
/// default until it is dragged. egui keeps the size it drew: squeezed by a small window, a
/// panel stayed that small when the window grew again.
fn held<R>(
    ui: &mut egui::Ui,
    id: &'static str,
    panel: egui::Panel,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let (ctx, id) = (ui.ctx().clone(), egui::Id::new(id));
    let dragged = id.with("dragged");
    ctx.data_mut(|d| match d.get_persisted::<egui::Vec2>(dragged) {
        // Only the size counts: egui places the panel itself.
        Some(size) => {
            let outer_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            d.insert_persisted(id, egui::PanelState { outer_rect });
        }
        None => d.remove::<egui::PanelState>(id),
    });
    let shown = panel.show(ui, add);
    // egui's id for the panel's separator.
    let handle = ctx.read_response(id.with("__resize"));
    if handle.is_some_and(|r| r.drag_stopped()) {
        ctx.data_mut(|d| d.insert_persisted(dragged, shown.response.rect.size()));
    }
    shown
}

fn stream_ui(
    ui: &mut egui::Ui,
    s: &mut StreamSession,
    c: &mut Compose,
    composes: bool,
    draft: &mut Request,
    vars: &HashMap<String, String>,
) {
    let (total, shown) = {
        let log = s.log.lock().unwrap();
        s.filter.update(&log);
        (log.events.len(), s.filter.hits.len())
    };
    ui.horizontal(|ui| {
        if s.live {
            // A spinner here drew every frame for as long as the connection lasted.
            dot(ui, GREEN);
            let secs = format!("{:.0}", s.started.elapsed().as_secs_f32());
            ui.label(tf("Connected {} s", &[&secs]));
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        } else {
            ui.weak(t("Not connected"));
        }
        match s.filter.active() {
            true => ui.weak(tf("· {} of {} events", &[&shown, &total])),
            false => ui.weak(tf("· {} events", &[&total])),
        };
        if icon_button(ui, icon::ERASER, t("Clear"), None)
            .on_hover_text(t("Clear"))
            .clicked()
        {
            s.log.lock().unwrap().clear();
            s.selected = None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let f = &mut s.filter;
            ui.add(
                egui::TextEdit::singleline(&mut f.text)
                    .hint_text(t("Filter messages"))
                    .desired_width(160.0),
            );
            for (dir, glyph, label) in [
                (false, icon::ARROW_UP, t("Sent only")),
                (true, icon::ARROW_DOWN, t("Received only")),
            ] {
                let on = f.received == Some(dir);
                if icon_button(ui, glyph, label, Some(on))
                    .on_hover_text(label)
                    .clicked()
                {
                    f.received = (!on).then_some(dir);
                }
            }
        });
    });
    if composes && composer(ui, c, draft, s.outgoing.is_some()) {
        let sent = s.send_compose(c, Some(draft), vars);
        c.error = sent.err().unwrap_or_default();
    }
    ui.separator();
    let log = s.log.lock().unwrap();
    // Again: the connection may have logged more since the counts above.
    s.filter.update(&log);
    let filtered = s.filter.active().then_some(&s.filter.hits);
    // The selected event, whole, under the list; gone once it scrolls out of the log.
    let selected = s.selected.as_ref().map(|(n, _)| *n);
    let at = |n: u64| n.checked_sub(log.dropped).map(|i| i as usize);
    if selected.and_then(at).is_none_or(|i| i >= log.events.len()) {
        s.selected = None;
    }
    let (mut close_detail, mut listed) = (false, true);
    if let Some((_, text)) = &s.selected {
        listed = under_list(ui, "stream-detail", 160.0, |ui| {
            ui.horizontal(|ui| {
                if icon_button(ui, icon::COPY, t("Copy"), None)
                    .on_hover_text(t("Copy"))
                    .clicked()
                {
                    ui.ctx().copy_text(text.clone());
                }
                ui.weak(human_size(text.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close_detail = icon_button(ui, icon::X, t("Close"), None)
                        .on_hover_text(t("Close"))
                        .clicked();
                });
            });
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(text.as_str()).monospace())
                            .selectable(true)
                            .wrap(),
                    );
                });
        });
    }
    if close_detail {
        s.selected = None;
    }
    if !listed {
        return;
    }
    // One line per event and only the rows in view laid out: 5000 wrapped messages
    // would cost gigabytes of text layout every frame.
    let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
    let opened = s.opened;
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .min_scrolled_height(LIST_LEAST)
        .stick_to_bottom(true)
        .show_rows(
            ui,
            row_h,
            filtered.map_or(log.events.len(), VecDeque::len),
            |ui, rows| {
                // As the response body's rows: no taller than `row_h`.
                ui.spacing_mut().interact_size.y = row_h;
                for row in rows {
                    let i = filtered.map_or(row, |hits| (hits[row] - log.dropped) as usize);
                    let (at, event) = &log.events[i];
                    let (badge, color, text) = match event {
                        Event::Open(t) => ("OPEN", GREEN, t),
                        Event::Info(t) => ("INFO", Color32::GRAY, t),
                        Event::In(t) => ("IN", Color32::from_rgb(90, 160, 230), t),
                        Event::Out(t) => ("OUT", ORANGE, t),
                        Event::Closed(t) => ("CLOSED", Color32::GRAY, t),
                        Event::Error(t) => ("ERROR", RED, t),
                    };
                    let n = log.dropped + i as u64;
                    ui.horizontal(|ui| {
                        ui.set_height(row_h);
                        let since = format!("{:.3}", at.as_secs_f32());
                        ui.weak(clock(opened + *at, *UTC_OFFSET))
                            .on_hover_text(tf("+{} s after connecting", &[&since]));
                        ui.add_sized(
                            [56.0, row_h],
                            egui::Label::new(
                                RichText::new(badge).color(color).strong().monospace(),
                            ),
                        );
                        let line: String = text
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(300)
                            .collect();
                        let mut line = RichText::new(line).monospace();
                        if selected == Some(n) {
                            line = line.background_color(ui.visuals().selection.bg_fill);
                        }
                        let row = ui.add(
                            egui::Label::new(line)
                                .truncate()
                                .sense(egui::Sense::click()),
                        );
                        if row.on_hover_text(t("Click to see it whole")).clicked() {
                            clicked = Some((n, text));
                        }
                    });
                }
            },
        );
    if let Some((n, text)) = clicked {
        s.selected = match selected == Some(n) {
            true => None,
            // Already capped at MAX_EVENT_TEXT.
            false => Some((n, pretty_event(text))),
        };
    }
}

/// The box a stream's messages are typed in, under its bar: there before Connect and after
/// the connection ends too, Send greyed, so a message can be ready. Returns whether Send
/// was pressed.
fn composer(ui: &mut egui::Ui, c: &mut Compose, draft: &mut Request, can_send: bool) -> bool {
    let method = draft.method.as_str();
    let (mqtt, nats, saved) = (&mut draft.mqtt, &mut draft.nats, &mut draft.messages);
    if method == "NATS" {
        // Part of the request, as MQTT's topic is. Wrapped: in a narrow pane the row ran
        // on past the edge, and took Send and the buttons under it out with it.
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Publish to"));
            ui.add(
                egui::TextEdit::singleline(&mut nats.subject)
                    .hint_text("orders.new")
                    .font(egui::TextStyle::Monospace)
                    .desired_width(240.0),
            );
            use model::NatsSend::*;
            let names = |s: model::NatsSend| match s {
                Publish => (
                    t("Publish"),
                    t("Sends it; nothing says whether anyone got it"),
                ),
                Request => (
                    t("Request"),
                    t("Request waits for the first reply, on an inbox of its own"),
                ),
                JetStream => (
                    t("JetStream publish"),
                    t("Waits for a stream to store it, and says which and where"),
                ),
            };
            wrap_before(ui, ui.spacing().combo_width);
            combo("nats-send")
                .selected_text(names(nats.send).0)
                .show_ui(ui, |ui| {
                    for s in [Publish, Request, JetStream] {
                        let (name, hint) = names(s);
                        selectable_value(ui, &mut nats.send, s, name).on_hover_text(hint);
                    }
                });
            // A request answers on its own inbox.
            if nats.send == model::NatsSend::Publish {
                ui.add(
                    egui::TextEdit::singleline(&mut nats.reply)
                        .hint_text(t("Reply subject (optional)"))
                        .font(egui::TextStyle::Monospace)
                        .desired_width(200.0),
                );
            }
        });
    }
    if method == "MQTT" {
        // Part of the request, as in Postman, so it's there next time.
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Publish to"));
            ui.add(
                egui::TextEdit::singleline(&mut mqtt.topic)
                    .hint_text("devices/42/cmd")
                    .font(egui::TextStyle::Monospace)
                    .desired_width(240.0),
            );
            wrap_before(ui, 72.0);
            qos_box(ui, "publish-qos", &mut mqtt.qos);
            ui.checkbox(&mut mqtt.retain, t("Retain"))
                .on_hover_text(t("The broker keeps it for whoever subscribes later"));
        });
    }
    let socketio = method == "SOCKETIO";
    if socketio {
        // Its own field, as in Postman and Hoppscotch: typed into the message, the name
        // was easy to miss.
        ui.horizontal(|ui| {
            ui.label(t("Event"));
            ui.add(
                egui::TextEdit::singleline(&mut c.event)
                    .hint_text(t("chat; empty: the message names it"))
                    .font(egui::TextStyle::Monospace)
                    .desired_width(220.0),
            );
            ui.checkbox(&mut c.ack, t("Ack")).on_hover_text(t(
                "Ask the server to acknowledge it: its answer shows as \"ack\" with the same number",
            ));
        });
    }
    let named = socketio && !c.event.trim().is_empty();
    let mut send = false;
    ui.horizontal(|ui| {
        let send_w = 70.0;
        let id = egui::Id::new("compose");
        let hint = match (method, c.encoding) {
            ("GRPC", _) => t("Message (JSON)"),
            ("SOCKETIO", _) if named => t("Its argument: JSON, or text"),
            ("SOCKETIO", _) => t("An event and its argument: chat {\"text\": \"hi\"}"),
            ("WS", 1) => "SGVsbG8sIHdvcmxk",
            ("WS", 2) => "48 65 6c 6c 6f",
            _ => t("Message"),
        };
        if crate::varedit::too_big(ui, id, &mut c.text).is_none() {
            let width = ui.available_width() - send_w - 8.0;
            // Four lines, then it scrolls: grown with a pasted payload, it pushed the log
            // under it out of sight. In a row there's no height to fill, so a scroll area
            // keeps to its least, 64px.
            egui::ScrollArea::vertical()
                .id_salt("compose-scroll")
                .max_width(width)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut c.text)
                            .id(id)
                            .desired_rows(4)
                            .font(egui::TextStyle::Monospace)
                            .hint_text(hint)
                            .desired_width(width),
                    );
                    if edit.changed() {
                        c.error.clear();
                    }
                });
        }
        ui.vertical(|ui| {
            let button = (ui.add_enabled_ui(can_send, |ui| {
                ui.add_sized([send_w, 22.0], icon_text(ui, icon::SEND, t("Send")))
            }))
            .inner;
            send = button
                .on_hover_text(shortcut_label(ui.ctx(), &SEND))
                .on_disabled_hover_text(t("Connect first"))
                .clicked();
            if method == "WS" {
                let names = [t("Text"), "Base64", "Hex"];
                combo("ws-encoding")
                    .width(send_w - 8.0)
                    .show_index(ui, &mut c.encoding, names.len(), |i| names[i])
                    .on_hover_text(t("Base64 and hex are decoded and sent as a binary message"));
            }
            ui.horizontal(|ui| match named {
                // Kept whole, name and argument; one picked from the list names itself.
                true => {
                    let whole = stream::event_with(c.event.trim(), &c.text);
                    let mut picked = whole.clone();
                    saved_messages(ui, &mut picked, saved);
                    if picked != whole {
                        (c.text, c.event) = (picked, String::new());
                    }
                }
                false => saved_messages(ui, &mut c.text, saved),
            });
        });
    });
    // Only for what looks like JSON: parsing a big message every frame to know costs.
    if c.text.trim_start().starts_with(['{', '[']) {
        ui.horizontal(|ui| {
            if beautify(ui).clicked()
                && let Some(pretty) = http::pretty_json(&c.text)
            {
                c.text = pretty;
            }
            if minify(ui).clicked()
                && let Some(one) = http::minify_json(&c.text)
            {
                c.text = one;
            }
        });
    }
    if !c.error.is_empty() {
        ui.colored_label(RED, c.error.as_str());
    }
    send
}

/// Under Send: keep the typed message in the request, and the list of those kept, to put
/// one back in the compose box.
fn saved_messages(ui: &mut egui::Ui, compose: &mut String, saved: &mut Vec<String>) {
    let new = !compose.trim().is_empty() && !saved.contains(compose);
    let save = t("Save this message in the request");
    if (ui.add_enabled_ui(new, |ui| icon_button(ui, icon::BOOKMARK, save, None)))
        .inner
        .on_hover_text(save)
        .on_disabled_hover_text(save)
        .clicked()
    {
        saved.push(compose.clone());
    }
    let label = tf("Saved messages ({})", &[&saved.len()]);
    let list = icon_button(ui, icon::LIST, &label, None).on_hover_text(&label);
    egui::Popup::menu(&list).show(|ui| {
        if saved.is_empty() {
            ui.weak(t("None yet: type a message and press the bookmark."));
        }
        let mut remove = None;
        for (i, message) in saved.iter().enumerate() {
            ui.horizontal(|ui| {
                let first: String = message
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect();
                if ui.button(first).on_hover_text(message.as_str()).clicked() {
                    *compose = message.clone();
                    ui.close();
                }
                if icon_button(ui, icon::X, t("Remove"), None)
                    .on_hover_text(t("Remove"))
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            saved.remove(i);
        }
    });
}

/// The open request's past responses, newest first, and what the user did with them.
struct Past {
    list: Vec<store::ResponseMeta>,
    pick: Option<i64>,
    delete: Option<i64>,
    clear: bool,
}

/// Postman's response history: earlier responses of this request, to look back at.
fn past_menu(ui: &mut egui::Ui, past: &mut Past, shown: Option<i64>) {
    if past.list.is_empty() {
        return;
    }
    let (text, label) = match past.list.iter().find(|m| Some(m.id) == shown) {
        Some(m) => (ago(m.at), tf("History: {}", &[&ago(m.at)])),
        None => (String::new(), t("History").into()),
    };
    let image = icon::HISTORY
        .image(ui.ctx(), icon_size(ui))
        .tint(ui.visuals().text_color());
    let menu = ui.menu_button((image, text), |ui| {
        for m in &past.list {
            let size = human_size(m.size) + if m.cut { "+" } else { "" };
            let text = format!("{}  ·  {} ms  ·  {size}  ·  {}", m.status, m.ms, ago(m.at));
            let text = RichText::new(text).color(status_color(m.status));
            ui.horizontal(|ui| {
                if ui
                    // Room for "200 · 12345 ms · 999.9 KB · 59 min ago", so the ×s line
                    // up; the grow atom keeps the text at the left of the wider button.
                    .add(
                        selectable(ui, shown == Some(m.id), (text, egui::Atom::grow()))
                            .min_size(egui::vec2(270.0, 0.0)),
                    )
                    .clicked()
                {
                    past.pick = Some(m.id);
                }
                if icon_button(ui, icon::X, t("Delete this response"), None)
                    .on_hover_text(t("Delete this response"))
                    .clicked()
                {
                    past.delete = Some(m.id);
                }
            });
        }
        ui.separator();
        // Not the sidebar's "Clear history", which drops the sent requests.
        if (ui.add(menu_item(
            ui,
            Some(icon::TRASH),
            t("Clear response history"),
        )))
        .clicked()
        {
            past.clear = true;
        }
    });
    named(menu.response, &label, None).on_hover_text(tf(
        "Earlier responses to this request (the last {})",
        &[&store::MAX_RESPONSES],
    ));
}

/// "Default" (empty) or one of `families`.
fn font_picker<'a>(
    ui: &mut egui::Ui,
    id: &str,
    font: &mut String,
    families: impl Iterator<Item = &'a String>,
) {
    let shown = match font.is_empty() {
        true => t("Default").to_owned(),
        false => font.clone(),
    };
    combo(id)
        .selected_text(shown)
        .width(260.0)
        .show_ui(ui, |ui| {
            selectable_value(ui, font, String::new(), t("Default"));
            for f in families {
                selectable_value(ui, font, f.clone(), f);
            }
        });
}

/// Status, time (hover: where it went), size (hover: headers and body) and version.
fn status_line(ui: &mut egui::Ui, view: &ResponseView) {
    let h = &view.head;
    ui.label(
        RichText::new(format!("{} {}", h.status, h.reason))
            .strong()
            .color(status_color(h.status)),
    )
    .on_hover_text(t(status_meaning(h.status)));
    let ms = ui.weak(format!("{} ms", h.elapsed.as_millis()));
    if let Some(waited) = h.sent.waited {
        let hops = match h.sent.hops.len() {
            0 => String::new(),
            1 => t(", the redirect included").into(),
            n => tf(", {} redirects included", &[&n]),
        };
        let connect: String = match h.sent.connect_phases() {
            Some(phases) => (phases.iter())
                .map(|(name, d)| format!("{name} {} ms\n", d.as_millis()))
                .collect(),
            None => t("Reused an open connection\n").into(),
        };
        let connected = waited.saturating_sub(h.sent.connect.unwrap_or_default());
        ms.on_hover_text(tf(
            "{}Waiting (TTFB) {} ms{}\nDownload {} ms",
            &[
                &connect,
                &connected.as_millis(),
                &hops,
                &h.elapsed.saturating_sub(waited).as_millis(),
            ],
        ));
    }
    // As received, before any re-indenting for display.
    let headers: usize = (h.headers.iter()).map(|(k, v)| k.len() + v.len() + 4).sum();
    let sizes = tf(
        "Headers {}\nBody {}",
        &[&human_size(headers), &human_size(view.raw_size)],
    );
    if h.truncated {
        ui.colored_label(ORANGE, tf("{} (cut)", &[&human_size(view.raw_size)]))
            .on_hover_text(tf(
                "{}\nOnly the first {} were kept, to save memory.",
                &[&sizes, &human_size(view.raw_size)],
            ));
    } else {
        ui.weak(human_size(view.raw_size)).on_hover_text(sizes);
    }
    ui.weak(&h.version);
}

/// Returns an example to save when the user asked for one.
/// `wrap` is the word-wrap switch; `save_file` and `open_external` are set when the user asks
/// to save the body or see it in a browser.
// Each is a separate App field borrowed for the pane; a struct for this one call would
// only rename them.
#[allow(clippy::too_many_arguments)]
/// Folds the response where it is: down to a bar under the request, or right to a strip
/// beside it (`beside`). `key` is the shortcut that does too.
fn fold_button(ui: &mut egui::Ui, key: &str, beside: bool) -> bool {
    let hint = format!("{} ({key})", t("Hide the response"));
    let arrow = match beside {
        true => icon::CHEVRON_RIGHT,
        false => icon::CHEVRON_DOWN,
    };
    icon_button(ui, arrow, t("Hide the response"), None)
        .on_hover_text(hint)
        .clicked()
}

#[allow(clippy::too_many_arguments)]
fn response_ui(
    ui: &mut egui::Ui,
    shown: &mut Shown,
    tab: &mut RespTab,
    wrap: &mut bool,
    save_file: &mut bool,
    open_external: &mut bool,
    past: &mut Past,
    recent: &mut Vec<String>,
    hide: &mut bool,
    beside: bool,
    status: &mut String,
) -> Option<Example> {
    let mut example = None;
    // A tab from the previous run may not exist in this one; fall back to the body before
    // drawing, so the tab strip and the body's tools agree with what is shown.
    *tab = match *tab {
        RespTab::Console if shown.logs.is_empty() => RespTab::Body,
        RespTab::Headers if shown.result.is_err() => RespTab::Body,
        RespTab::Cookies
            if (shown.result.as_ref()).is_ok_and(|v| v.cookies.is_empty())
                || shown.result.is_err() =>
        {
            RespTab::Body
        }
        RespTab::Timeline
            if (shown.result.as_ref()).is_ok_and(|v| v.head.sent.method.is_empty())
                || shown.result.is_err() =>
        {
            RespTab::Body
        }
        t => t,
    };
    let passed = shown.tests.iter().filter(|t| t.passed).count();
    // Two rows, so a narrow pane wraps them instead of drawing one control over another.
    // The status comes first: it matters more than the actions, which wrap at the right.
    ui.horizontal(|ui| {
        match &shown.result {
            Ok(view) => status_line(ui, view),
            // The reason in the bar too, as Postman's "Could not send request" does: the
            // chain below can start with a line that says little.
            Err(e) => {
                ui.add(egui::Label::new(RichText::new(failure_line(e)).color(RED)).truncate())
                    .on_hover_text(e.as_str());
            }
        }
        let actions = egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true);
        ui.with_layout(actions, |ui| {
            let key = shortcut_label(ui.ctx(), &KEYED_ACTIONS[5].0);
            *hide = fold_button(ui, &key, beside);
            if let Ok(view) = &mut shown.result {
                // What the tab shows, said in the status bar: it copied the body from any
                // tab, without a word. Cookies, Tests and Console copy row by row.
                let binary = view.head.bytes.is_some();
                let what = match *tab {
                    RespTab::Timeline => Some(t("Copy the timeline")),
                    RespTab::Headers => Some(t("Copy the headers")),
                    RespTab::Body if !binary => Some(t("Copy body")),
                    _ => None,
                };
                if let Some(what) = what
                    && icon_button(ui, icon::COPY, t("Copy"), None)
                        .on_hover_text(what)
                        .clicked()
                {
                    let (text, done) = match *tab {
                        RespTab::Timeline => (view.head.timeline(), t("Copied the timeline")),
                        RespTab::Headers => {
                            let lines =
                                view.head.headers.iter().map(|(k, v)| format!("{k}: {v}\n"));
                            (lines.collect(), t("Copied the headers"))
                        }
                        _ => (view.text.clone(), t("Copied the body")),
                    };
                    ui.ctx().copy_text(text);
                    *status = done.into();
                }
                if icon_button(ui, icon::DOWNLOAD, t("Save…"), None)
                    .on_hover_text(t("Save the body to a file, as received"))
                    .clicked()
                {
                    *save_file = true;
                }
                if external_type(&view.head).is_some()
                    && icon_button(ui, icon::EXTERNAL, t("Open in browser"), None)
                        .on_hover_text(t("Show it in your browser, or the system's PDF viewer"))
                        .clicked()
                {
                    *open_external = true;
                }
                // Examples hold text.
                if !binary
                    && icon_button(ui, icon::BOOKMARK, t("Save as example"), None)
                        .on_hover_text(t("Save as example: keep this response with the request"))
                        .clicked()
                {
                    let h = &view.head;
                    let content_type = h
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    example = Some(Example {
                        name: format!("{} {}", h.status, h.reason).trim().to_owned(),
                        status: h.status,
                        content_type,
                        body: view.unfiltered.clone().unwrap_or_else(|| view.text.clone()),
                    });
                }
            }
            past_menu(ui, past, shown.past);
        });
    });
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Ok(view) = &mut shown.result
                && *tab == RespTab::Body
                && view.head.bytes.is_none()
                && view.held.is_none()
            {
                let svg = external_type(&view.head) == Some("svg");
                if !view.preview
                    && icon_button(ui, icon::WRAP, t("Wrap"), Some(*wrap))
                        .on_hover_text(t("Wrap long lines"))
                        .clicked()
                {
                    *wrap = !*wrap;
                }
                // One control for how the body is shown, when there is a choice.
                if view.other.is_some() || svg {
                    segmented(ui, |ui| {
                        // Right to left: Raw is added first to sit on the right. An SVG that
                        // isn't valid XML has no Pretty, but Raw still leaves the preview.
                        if (view.other.is_some() || svg)
                            && (ui.add(
                                egui::Button::new(t("Raw")).selected(!view.pretty && !view.preview),
                            ))
                            .on_hover_text(t("As received"))
                            .clicked()
                        {
                            view.preview = false;
                            view.set_pretty(false);
                        }
                        if view.other.is_some()
                            && (ui.add(
                                egui::Button::new(t("Pretty"))
                                    .selected(view.pretty && !view.preview),
                            ))
                            .clicked()
                        {
                            view.preview = false;
                            view.set_pretty(true);
                        }
                        if svg
                            && ui
                                .add(egui::Button::new(t("Preview")).selected(view.preview))
                                .clicked()
                        {
                            view.preview = true;
                            view.find.close();
                        }
                    });
                }
                let shortcut = shortcut_label(ui.ctx(), &FIND);
                if !view.preview
                    && icon_button(ui, icon::SEARCH, t("Find"), Some(view.find.open))
                        .on_hover_text(tf("Find ({})", &[&shortcut]))
                        .clicked()
                {
                    match view.find.open {
                        true => view.find.close(),
                        false => (view.find.open, view.find.focus) = (true, true),
                    }
                }
                ui.separator();
            }
            let tabs = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
            ui.with_layout(tabs, |ui| {
                match &shown.result {
                    Ok(view) => {
                        let h = &view.head;
                        selectable_value(ui, tab, RespTab::Body, t("Body"));
                        selectable_value(
                            ui,
                            tab,
                            RespTab::Headers,
                            tf("Headers ({})", &[&h.headers.len()]),
                        );
                        let cookies = view.cookies.len();
                        if cookies > 0 {
                            selectable_value(
                                ui,
                                tab,
                                RespTab::Cookies,
                                tf("Cookies ({})", &[&cookies]),
                            )
                            .on_hover_text(t("What this response's Set-Cookie headers set"));
                        }
                        // gRPC goes out its own way and isn't recorded.
                        if !h.sent.method.is_empty() {
                            selectable_value(ui, tab, RespTab::Timeline, t("Timeline"))
                                .on_hover_text(t("What was sent, redirects, and what came back"));
                        }
                    }
                    Err(_) => {
                        selectable_value(ui, tab, RespTab::Body, t("Error"));
                    }
                }
                // Always there, as Postman's Test Results: hidden, it was never found.
                let label =
                    match (shown.tests.len(), passed == shown.tests.len()) {
                        (0, _) => RichText::new(t("Tests")),
                        (n, all) => RichText::new(tf("Tests ({}/{})", &[&passed, &n]))
                            .color(if all { GREEN } else { RED }),
                    };
                selectable_value(ui, tab, RespTab::Tests, label);
                if !shown.logs.is_empty() {
                    selectable_value(
                        ui,
                        tab,
                        RespTab::Console,
                        tf("Console ({})", &[&shown.logs.len()]),
                    );
                }
            });
        });
    });
    // A row of its own: in the bar it squeezed out the tabs left of it.
    if *tab == RespTab::Body
        && let Ok(view) = &mut shown.result
        && view.find.open
        && view.head.bytes.is_none()
        && !view.preview
    {
        ui.horizontal(|ui| find_bar(ui, view));
    }
    // Beside the find bar, above the line: both narrow what the body below shows. A held
    // body has no `other` yet.
    if *tab == RespTab::Body
        && let Ok(view) = &mut shown.result
        && view.other.is_some()
        && view.head.bytes.is_none()
        && !view.preview
    {
        filter_bar(ui, view, recent);
    }
    ui.separator();
    // A tab clicked above shows in this frame.
    match (*tab, &mut shown.result) {
        (RespTab::Tests, _) if shown.tests.is_empty() => {
            ui.add_space(8.0);
            ui.weak(t("No tests ran. Add checks in the Asserts tab, or pm.test(…) in the Post-response script."));
        }
        (RespTab::Tests, _) => {
            // None: all; else only passed (true) or failed (false) ones.
            let id = egui::Id::new("tests-filter");
            let mut only: Option<bool> = ui.data(|d| d.get_temp(id)).flatten();
            let passed = shown.tests.iter().filter(|t| t.passed).count();
            let failed = shown.tests.len() - passed;
            ui.horizontal(|ui| {
                selectable_value(ui, &mut only, None, tf("All ({})", &[&shown.tests.len()]));
                selectable_value(ui, &mut only, Some(true), tf("Passed ({})", &[&passed]));
                selectable_value(ui, &mut only, Some(false), tf("Failed ({})", &[&failed]));
            });
            ui.data_mut(|d| d.insert_temp(id, only));
            egui::ScrollArea::vertical()
                .id_salt("response-tests")
                .auto_shrink(false)
                .show(ui, |ui| {
                    for t in (shown.tests.iter()).filter(|t| only.is_none_or(|p| t.passed == p)) {
                        ui.horizontal(|ui| {
                            let (badge, color) = if t.passed {
                                ("PASS", GREEN)
                            } else {
                                ("FAIL", RED)
                            };
                            ui.label(RichText::new(badge).monospace().strong().color(color));
                            ui.add(egui::Label::new(t.name.as_str()).selectable(true));
                        });
                        if let Some(e) = &t.error {
                            ui.add(
                                egui::Label::new(RichText::new(e).monospace().weak())
                                    .selectable(true),
                            );
                        }
                    }
                });
        }
        (RespTab::Console, _) => {
            egui::ScrollArea::vertical()
                .id_salt("response-console")
                .auto_shrink(false)
                .show(ui, |ui| {
                    for line in &shown.logs {
                        ui.add(egui::Label::new(RichText::new(line).monospace()).selectable(true));
                    }
                });
        }
        (_, Err(e)) => {
            // A long `caused by:` chain ran past the bottom.
            egui::ScrollArea::vertical()
                .id_salt("response-error")
                .auto_shrink(false)
                .show(ui, |ui| {
                    let text = RichText::new(e.as_str()).monospace();
                    ui.add(egui::Label::new(text).selectable(true));
                });
        }
        (RespTab::Headers, Ok(view)) => {
            egui::ScrollArea::vertical()
                .id_salt("response-headers")
                .auto_shrink(false)
                .show(ui, |ui| {
                    egui::Grid::new("resp-headers")
                        .num_columns(2)
                        .striped(true)
                        .show(ui, |ui| {
                            // Titled, as the request's tables are.
                            ui.weak(t("Name"));
                            ui.weak(t("Value"));
                            ui.end_row();
                            for (k, v) in &view.head.headers {
                                ui.add(
                                    egui::Label::new(RichText::new(k).strong()).selectable(true),
                                );
                                // A Grid doesn't wrap, and this pane doesn't scroll sideways:
                                // a long CSP or Link value would run off the edge.
                                ui.add(egui::Label::new(v.as_str()).wrap().selectable(true));
                                ui.end_row();
                            }
                        });
                });
        }
        (RespTab::Cookies, Ok(view)) => {
            egui::ScrollArea::both()
                .id_salt("response-cookies")
                .auto_shrink(false)
                .show(ui, |ui| {
                    egui::Grid::new("resp-cookies")
                        .num_columns(6)
                        .striped(true)
                        .show(ui, |ui| {
                            let titles = [
                                t("Name"),
                                t("Value"),
                                t("Domain"),
                                t("Path"),
                                t("Expires"),
                                t("Flags"),
                            ];
                            for title in titles {
                                ui.strong(title);
                            }
                            ui.end_row();
                            for c in &view.cookies {
                                let expires = c.expires.as_deref().unwrap_or(t("Session"));
                                for cell in [&c.name, &c.value, &c.domain, &c.path] {
                                    ui.add(egui::Label::new(cell.as_str()).selectable(true));
                                }
                                ui.label(expires);
                                ui.label(&c.flags);
                                ui.end_row();
                            }
                        });
                });
        }
        (RespTab::Timeline, Ok(view)) => {
            egui::ScrollArea::both()
                .id_salt("response-timeline")
                .auto_shrink(false)
                .show(ui, |ui| {
                    let text = RichText::new(view.head.timeline()).monospace();
                    ui.add(egui::Label::new(text).selectable(true).extend());
                });
        }
        (_, Ok(view)) if view.head.bytes.is_some() || view.preview => {
            binary_body(ui, view, save_file)
        }
        (_, Ok(view)) if view.held.is_some() => {
            ui.add_space(8.0);
            ui.label(tf(
                "This body is {}: showing it takes a moment and a lot of memory.",
                &[&human_size(view.raw_size)],
            ));
            ui.horizontal(|ui| {
                if ui.button(t("Show anyway")).clicked() {
                    view.reveal();
                }
                if ui
                    .add(icon_text(ui, icon::DOWNLOAD, t("Save to file…")))
                    .clicked()
                {
                    *save_file = true;
                }
            });
        }
        (_, Ok(view)) => {
            let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let char_w = ui.ctx().fonts_mut(|f| f.glyph_width(&font, '0'));
            let digits = view.line_starts.len().max(1).ilog10() as usize + 1;
            // Pretty JSON only: folding finds a block's end by its indentation.
            let foldable = view.json && (view.pretty || view.unfiltered.is_some());
            let arrow_w = if foldable { char_w * 1.5 } else { 0.0 };
            let spacing = ui.spacing().item_spacing.x;
            let arrow = if foldable { arrow_w + spacing } else { 0.0 };
            // The whole body as pretty JSON: a line's `+` filters to the path of its value.
            let pickable = view.json && view.pretty && view.unfiltered.is_none();
            let plus = if pickable { arrow_w + spacing } else { 0.0 };
            let gutter = (digits + 1) as f32 * char_w + spacing + arrow + plus;
            if *wrap {
                let width = ui.available_width() - gutter - ui.spacing().scroll.bar_width;
                let cols = (width / char_w).floor().max(20.0) as usize;
                if view.wrapped.as_ref().is_none_or(|(c, _)| *c != cols) {
                    view.wrapped = Some((cols, wrap_rows(&view.text, &view.line_starts, cols)));
                }
            }
            let rows: &[Row] = match (&view.wrapped, *wrap) {
                (Some((_, rows)), true) => rows,
                _ => &[],
            };
            let mut area = match *wrap {
                true => egui::ScrollArea::vertical(),
                false => egui::ScrollArea::both(),
            }
            .id_salt("response-body")
            .auto_shrink(false);
            let mut scroll_to = None;
            if std::mem::take(&mut view.find.scroll)
                && let Some(at) = view.find.hits.get(view.find.current).map(|h| h.start)
            {
                let line = view.line_starts.partition_point(|&s| s <= at) - 1;
                // A hit inside a folded block opens it.
                view.folds
                    .retain(|&open, &mut close| !(open < line && line <= close));
                scroll_to = Some(
                    match *wrap {
                        true => rows.partition_point(|r| r.start <= at),
                        false => line + 1,
                    } - 1,
                );
            }
            // Folds as hidden lines, then as hidden rows when wrapped.
            let mut hidden = hidden_ranges(&view.folds);
            if *wrap {
                let row_of = |line: usize| match view.line_starts.get(line) {
                    Some(&s) => rows.partition_point(|r| r.start < s),
                    None => rows.len(),
                };
                for (first, n) in &mut hidden {
                    let row = row_of(*first);
                    (*first, *n) = (row, row_of(*first + *n) - row);
                }
            }
            let total = if *wrap {
                rows.len()
            } else {
                view.line_starts.len()
            };
            let count = total - hidden.iter().map(|&(_, n)| n).sum::<usize>();
            if let Some(row) = scroll_to {
                let before: usize = (hidden.iter())
                    .filter(|&&(first, n)| first + n <= row)
                    .map(|&(_, n)| n)
                    .sum();
                // A few lines of context above the hit.
                let pitch = row_height + ui.spacing().item_spacing.y;
                area = area.vertical_scroll_offset((row - before).saturating_sub(3) as f32 * pitch);
            }
            let weak = ui.visuals().weak_text_color();
            let mut toggle = None;
            let mut pick = None;
            let pointer = ui.input(|i| i.pointer.hover_pos());
            crate::varedit::track_label_selection(ui);
            area.show_rows(ui, row_height, count, |ui, range| {
                // A horizontal row is at least `interact_size.y` tall: as tall as a control
                // (22 pt), it outgrew `show_rows`' row height, so lines spread apart and
                // scrolling counted the wrong rows.
                ui.spacing_mut().interact_size.y = row_height;
                for i in range.map(|v| unhide(&hidden, v)) {
                    let (start, end, line, in_string) = match *wrap {
                        true => {
                            let end = rows.get(i + 1).map_or(view.text.len(), |r| r.start);
                            (rows[i].start, end, rows[i].line, rows[i].in_string)
                        }
                        false => {
                            let end = view.line_starts.get(i + 1).copied();
                            (
                                view.line_starts[i],
                                end.unwrap_or(view.text.len()),
                                i as u32 + 1,
                                false,
                            )
                        }
                    };
                    let mut cut = end.min(start + MAX_LINE);
                    while !view.text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    let end = start + view.text[start..cut].trim_end().len();
                    let folded = hidden
                        .binary_search_by_key(&(i + 1), |&(first, _)| first)
                        .is_ok();
                    ui.horizontal(|ui| {
                        if pickable {
                            let size = egui::vec2(arrow_w, row_height);
                            let (rect, click) = ui.allocate_exact_size(size, egui::Sense::click());
                            let at = line as usize;
                            // A line holding a value: not the root's, not a closing bracket.
                            let value = at > 1 && {
                                let text = view.text[start..end].trim_start();
                                !text.starts_with(['}', ']'])
                            };
                            let row = pointer.is_some_and(|p| {
                                rect.y_range().contains(p.y)
                                    && ui.clip_rect().x_range().contains(p.x)
                            });
                            if value {
                                click.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        t("Filter to this value"),
                                    )
                                });
                                // Only on the row under the pointer: on every line it's noise.
                                if row {
                                    let color = match click.hovered() {
                                        true => ui.visuals().text_color(),
                                        false => weak,
                                    };
                                    icon::PLUS.paint(ui, rect, font.size.round(), color);
                                }
                                let click = click.on_hover_ui(|ui| {
                                    let path = json_path_at(&view.text, &view.line_starts, at - 1);
                                    ui.label(RichText::new(path.unwrap_or_default()).monospace());
                                });
                                if click.clicked() {
                                    pick = Some(at - 1);
                                }
                            }
                        }
                        let number = match line {
                            0 => String::new(),
                            n => n.to_string(),
                        };
                        ui.label(
                            RichText::new(format!("{number:>digits$}"))
                                .monospace()
                                .color(weak),
                        );
                        if foldable {
                            let size = egui::vec2(arrow_w, row_height);
                            let (rect, click) = ui.allocate_exact_size(size, egui::Sense::click());
                            let at = line as usize;
                            let opens = at > 0 && {
                                let end = view.line_starts.get(at).copied();
                                let text = &view.text
                                    [view.line_starts[at - 1]..end.unwrap_or(view.text.len())];
                                text.trim_end().ends_with(['{', '['])
                            };
                            if opens {
                                let (arrow, what) = match view.folds.contains_key(&(at - 1)) {
                                    true => (icon::CHEVRON_RIGHT, t("Unfold")),
                                    false => (icon::CHEVRON_DOWN, t("Fold")),
                                };
                                click.widget_info(|| {
                                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, what)
                                });
                                let color = if click.hovered() {
                                    ui.visuals().text_color()
                                } else {
                                    weak
                                };
                                arrow.paint(ui, rect, font.size.round(), color);
                                if click.clicked() {
                                    toggle = Some(at - 1);
                                }
                            }
                        }
                        ui.add(
                            egui::Label::new(highlighted(ui, view, start..end, in_string)).extend(),
                        )
                        .context_menu(crate::varedit::label_menu);
                        if folded {
                            let close = match view.text[start..end].ends_with('{') {
                                true => "… }",
                                false => "… ]",
                            };
                            ui.label(RichText::new(close).monospace().color(weak));
                        }
                    });
                }
            });
            if let Some(open) = toggle
                && view.folds.remove(&open).is_none()
                && let Some(close) = fold_end(&view.text, &view.line_starts, open)
            {
                view.folds.insert(open, close);
            }
            if let Some(path) = pick.and_then(|at| json_path_at(&view.text, &view.line_starts, at))
            {
                view.filter = path;
                view.apply_filter();
                if view.filter_error.is_empty() {
                    remember(recent, &view.applied);
                }
            }
        }
    }
    example
}

fn examples_editor(ui: &mut egui::Ui, examples: &mut Vec<Example>) {
    let mut remove = None;
    for (i, ex) in examples.iter_mut().enumerate() {
        // One saved from a response is named "200 OK": the status once, not "200 · 200 OK".
        let status = ex.status.to_string();
        let title = match ex.name.starts_with(&status) {
            true => ex.name.clone(),
            false => format!("{status} · {}", ex.name),
        };
        let title = RichText::new(title).color(status_color(ex.status));
        egui::CollapsingHeader::new(title)
            .id_salt(("example", i))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t("Name"));
                    ui.text_edit_singleline(&mut ex.name);
                    ui.label(t("Status"));
                    ui.add(egui::DragValue::new(&mut ex.status).range(100..=599));
                    if icon_button(ui, icon::TRASH, t("Delete example"), None)
                        .on_hover_text(t("Delete example"))
                        .clicked()
                    {
                        remove = Some(i);
                    }
                });
                // Saved from a response, so up to 16 MiB.
                let id = egui::Id::new(("example-body", i));
                if crate::varedit::too_big(ui, id, &mut ex.body).is_none() {
                    ui.add(
                        egui::TextEdit::multiline(&mut ex.body)
                            .id(id)
                            .code_editor()
                            .desired_rows(8)
                            .desired_width(f32::INFINITY),
                    );
                }
            });
    }
    if let Some(i) = remove {
        examples.remove(i);
    }
}

/// The find row: query, options, count, stepping, close.
fn find_bar(ui: &mut egui::Ui, view: &mut ResponseView) {
    let ResponseView { text, find, .. } = view;
    let edit = ui.add(
        egui::TextEdit::singleline(&mut find.query)
            .id(egui::Id::new("find"))
            .hint_text(t("Find"))
            .desired_width(220.0),
    );
    let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    let (enter, escape) = (edit.lost_focus() && enter, edit.lost_focus() && escape);
    // After the field has drawn: a click on the Find button would otherwise count as a
    // click elsewhere and take the focus straight back.
    if enter || std::mem::take(&mut find.focus) {
        edit.request_focus(); // keep typing / pressing Enter for the next hit
    }
    find_options(ui, &mut find.case, &mut find.word, &mut find.regex);
    let wanted = (find.query.clone(), find.case, find.word, find.regex);
    if wanted != find.searched {
        // Searched in place: lowercasing a copy of a 16 MiB body per keystroke was a
        // 16 MiB allocation each time.
        let built = crate::codeedit::pattern(&find.query, find.case, find.word, find.regex);
        (find.hits, find.error) = match built {
            _ if find.query.is_empty() => (Vec::new(), None),
            Ok(re) => (crate::codeedit::hits(&re, text), None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        find.searched = wanted;
        find.current = 0;
        find.scroll = !find.hits.is_empty();
    }
    let n = find.hits.len();
    if let Some(e) = &find.error {
        ui.colored_label(RED, t("bad pattern")).on_hover_text(e);
    } else if !find.query.is_empty() {
        let more = if n == MAX_HITS { "+" } else { "" };
        ui.weak(format!(
            "{}/{n}{more}",
            if n == 0 { 0 } else { find.current + 1 }
        ));
    }
    let prev = icon_button(ui, icon::ARROW_UP, t("Prev"), None)
        .on_hover_text(tf("Previous match ({})", &[&"Shift+Enter"]))
        .clicked();
    let next = icon_button(ui, icon::ARROW_DOWN, t("Next"), None)
        .on_hover_text(tf("Next match ({})", &[&"Enter"]))
        .clicked();
    let close = icon_button(ui, icon::X, t("Close"), None)
        .on_hover_text(t("Close (Esc)"))
        .clicked();
    if n > 0 {
        let shift = ui.input(|i| i.modifiers.shift);
        if next || (enter && !shift) {
            find.current = (find.current + 1) % n;
            find.scroll = true;
        } else if prev || (enter && shift) {
            find.current = (find.current + n - 1) % n;
            find.scroll = true;
        }
    }
    if close || escape {
        find.close();
    }
}

/// A body that isn't text, or an SVG in Preview: shown when it's a picture, else only
/// its size.
fn binary_body(ui: &mut egui::Ui, view: &mut ResponseView, save_file: &mut bool) {
    let ctx = ui.ctx().clone();
    // Before the drawing: a page turned here is drawn in the same frame.
    if view.pages > 1 {
        ui.horizontal(|ui| {
            let (page, pages) = (view.page, view.pages);
            let back = (ui.add_enabled_ui(page > 0, |ui| {
                icon_button(ui, icon::CHEVRON_LEFT, t("Previous page"), None)
            }))
            .inner;
            if back.on_hover_text(t("Previous page")).clicked() {
                (view.page, view.image) = (page - 1, None);
            }
            ui.label(tf("Page {} of {}", &[&(page + 1), &pages]));
            let next = (ui.add_enabled_ui(page + 1 < pages, |ui| {
                icon_button(ui, icon::CHEVRON_RIGHT, t("Next page"), None)
            }))
            .inner;
            if next.on_hover_text(t("Next page")).clicked() {
                (view.page, view.image) = (page + 1, None);
            }
        });
    }
    if view.image.is_none() {
        let (scale, side) = (ctx.pixels_per_point(), max_side(&ctx));
        let texture = |pixels: egui::ColorImage, size: [u32; 2]| {
            (
                ctx.load_texture("response-preview", pixels, Default::default()),
                size,
            )
        };
        view.image = Some(match &view.head.bytes {
            Some(bytes) if external_type(&view.head) == Some("pdf") => {
                pdf_pixels(bytes, view.page, scale, side).map(|(pixels, size, pages)| {
                    if view.pages != pages {
                        // The arrows above need another frame now that the count is known.
                        view.pages = pages;
                        ctx.request_repaint();
                    }
                    texture(pixels, size)
                })
            }
            Some(bytes) => decode_image(&ctx, bytes),
            None => svg_pixels(view.raw(), scale, side).map(|(p, size)| texture(p, size)),
        });
    }
    match view.image.as_ref().expect("decoded above") {
        Ok((texture, [w, h])) => {
            ui.weak(format!("{w} × {h}"));
            // As big as it is in points, unless that doesn't fit; an SVG's texture has
            // more pixels than that on a HiDPI screen, to stay sharp.
            let fit = ui.available_size();
            let size = egui::vec2(*w as f32, *h as f32);
            let image =
                egui::Image::from_texture(egui::load::SizedTexture::new(texture.id(), size));
            // An SVG is a page: drawn on white, as a browser shows it; black lines on the
            // dark theme would vanish.
            let page = view.head.bytes.is_none();
            ui.add(image.max_size(fit).bg_fill(match page {
                true => egui::Color32::WHITE,
                false => egui::Color32::TRANSPARENT,
            }));
        }
        Err(e) if view.head.bytes.is_none() => {
            ui.weak(tf(
                "This SVG can't be drawn ({}). Raw shows its text.",
                &[&e],
            ));
        }
        Err(e) => {
            let size = human_size(view.raw_size);
            ui.weak(tf("{} of binary data, not shown ({}).", &[&size, &e]));
            // A button that says it, rather than a note pointing at an icon in the bar.
            if ui
                .add(icon_text(ui, icon::DOWNLOAD, t("Save to file…")))
                .clicked()
            {
                *save_file = true;
            }
        }
    }
}

/// One page of a PDF, drawn as `svg_pixels` draws an SVG (on white, its size in points),
/// and the number of pages. A PDF is the server's: one hayro can't read must not take the
/// app down with it, so its panics end here as an error.
// ponytail: parsed again for each page turned, and drawn on the UI thread; a heavy page
// stalls a frame. Keep the parsed Pdf or draw on a thread if that shows.
fn pdf_pixels(
    bytes: &[u8],
    page: usize,
    scale: f32,
    side: u32,
) -> Result<(egui::ColorImage, [u32; 2], usize), String> {
    let draw = || {
        let pdf = hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes.to_vec())).map_err(
            |e| match e {
                hayro::hayro_syntax::LoadPdfError::Decryption(_) => t("it's encrypted").to_owned(),
                hayro::hayro_syntax::LoadPdfError::Invalid => t("not a PDF it can read").to_owned(),
            },
        )?;
        let pages = pdf.pages();
        let shown = pages.get(page).ok_or(t("it has no pages"))?;
        let (w, h) = shown.render_dimensions();
        let side = (side as f32).min(4096.0);
        let scale = scale.min(side / w.max(h));
        let settings = hayro::RenderSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            ..Default::default()
        };
        let cache = hayro::RenderCache::new();
        let pixmap = hayro::render(shown, &cache, &Default::default(), &settings);
        let size = [pixmap.width() as usize, pixmap.height() as usize];
        let pixels = egui::ColorImage::from_rgba_premultiplied(size, pixmap.data_as_u8_slice());
        Ok((pixels, [w.round() as u32, h.round() as u32], pages.len()))
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(draw))
        .unwrap_or_else(|_| Err(t("not a PDF it can read").into()))
}

fn max_side(ctx: &egui::Context) -> u32 {
    ctx.input(|i| i.max_texture_side) as u32
}

/// An SVG drawn at `scale` pixels per unit, less if that would pass `side` pixels or 64 MiB
/// (as `decode_image`), with its size in its own units.
// ponytail: drawn on the UI thread, as pictures are decoded; a huge SVG stalls a frame.
fn svg_pixels(svg: &str, scale: f32, side: u32) -> Result<(egui::ColorImage, [u32; 2]), String> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    // Reading the system's fonts costs time and memory; only text needs them.
    if svg.contains("<text") {
        std::sync::Arc::make_mut(&mut options.fontdb).load_system_fonts();
    }
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let side = (side as f32).min(4096.0);
    let scale = scale.min(side / w.max(h));
    let (pw, ph) = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or(t("it has no size"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let pixels =
        egui::ColorImage::from_rgba_premultiplied([pw as usize, ph as usize], pixmap.data());
    Ok((pixels, [w.round() as u32, h.round() as u32]))
}

/// PNG, JPEG, GIF (its first frame) and WebP. Bigger than the GPU takes, the picture is
/// scaled down to fit.
fn decode_image(
    ctx: &egui::Context,
    bytes: &[u8],
) -> Result<(egui::TextureHandle, [u32; 2]), String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    // A few bytes can claim a huge picture: 64 MiB decoded is 4096 × 4096.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    let size = [img.width(), img.height()];
    let side = max_side(ctx);
    let img = match size[0].max(size[1]) > side {
        true => img.thumbnail(side, side),
        false => img,
    };
    let rgba = img.into_rgba8();
    let pixels = [rgba.width() as usize, rgba.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(pixels, rgba.as_raw());
    Ok((
        ctx.load_texture("response-image", color, Default::default()),
        size,
    ))
}

/// One body row, JSON tokens coloured and find hits painted over it.
fn highlighted(
    ui: &egui::Ui,
    view: &ResponseView,
    line: std::ops::Range<usize>,
    in_string: bool,
) -> egui::WidgetText {
    let (text, find) = (&view.text, &view.find);
    let mut hit = find.hits.partition_point(|h| h.end <= line.start);
    let no_hits = find.hits.get(hit).is_none_or(|h| h.start >= line.end);
    if !view.json && no_hits {
        return RichText::new(&text[line]).monospace().into();
    }
    let tokens: Vec<(usize, Option<Kind>)> = match view.json {
        true => (json_tokens(&text[line.clone()], in_string).into_iter())
            .map(|(end, t)| (end, Some(t)))
            .collect(),
        false => vec![(line.len(), None)],
    };
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = egui::text::LayoutJob::default();
    let mut append = |range: std::ops::Range<usize>, color, background| {
        let format = egui::TextFormat {
            background,
            ..egui::TextFormat::simple(font.clone(), color)
        };
        job.append(&text[range], 0.0, format);
    };
    let mut pos = line.start;
    for (end, token) in tokens {
        let end = line.start + end;
        let color = token.map_or(ui.visuals().text_color(), |t| {
            crate::syntax::color(t, ui.visuals())
        });
        while pos < end {
            match find.hits.get(hit) {
                Some(h) if h.start < end && h.end > pos => {
                    if h.start > pos {
                        append(pos..h.start, color, Color32::TRANSPARENT);
                        pos = h.start;
                    }
                    let to = h.end.min(end);
                    let mark = match hit == find.current {
                        true => ORANGE,
                        false => Color32::from_rgb(240, 220, 90),
                    };
                    let done = h.end <= to;
                    append(pos..to, Color32::BLACK, mark);
                    pos = to;
                    if done {
                        hit += 1;
                    }
                }
                _ => {
                    append(pos..end, color, Color32::TRANSPARENT);
                    pos = end;
                }
            }
        }
    }
    job.into()
}

/// An icon reads to screen readers, and to tests, as the words it stands for; `selected`
/// for toggles.
fn named(r: egui::Response, label: &str, selected: Option<bool>) -> egui::Response {
    let enabled = r.enabled();
    r.widget_info(|| match selected {
        Some(on) => egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, on, label),
        None => egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label),
    });
    r
}

/// A text button's height: what every icon button and tab heading is, so a row of them
/// lines up whatever mix of widgets it holds.
fn button_height(ui: &egui::Ui) -> f32 {
    let text = ui.text_style_height(&egui::TextStyle::Button);
    (ui.spacing().interact_size.y).max(text + 2.0 * ui.spacing().button_padding.y)
}

/// Every icon button is this one square with its background, so icons side by side are
/// the same size and height (small_button, menu_button and toggle_value each had their
/// own padding). `on` makes it a toggle, drawn selected while on.
pub(crate) fn icon_button(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    on: Option<bool>,
) -> egui::Response {
    let r = square_button(ui, label, on);
    if ui.is_rect_visible(r.rect) {
        let v = match on {
            Some(true) => ui.style().interact_selectable(&r, true),
            _ => *ui.style().interact(&r),
        };
        icon.paint(ui, r.rect, icon_size(ui), v.text_color());
    }
    r
}

/// A tab's ×: the icon alone, its square drawn only under the pointer. A framed square
/// on every tab made the strip a row of grey boxes, heavier than the names.
fn tab_close(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let side = button_height(ui);
    let (rect, r) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let v = ui.style().interact(&r);
        let pointed = r.hovered() || r.is_pointer_button_down_on() || r.has_focus();
        if pointed {
            let back = rect.shrink(2.0);
            ui.painter()
                .rect_filled(back, v.corner_radius, v.weak_bg_fill);
        }
        let color = match pointed {
            true => v.text_color(),
            false => ui.visuals().weak_text_color(),
        };
        // Smaller than a toolbar's icons: it's beside a name, not a button of its own.
        icon::X.paint(ui, rect, (icon_size(ui) * 0.8).round(), color);
    }
    named(r, label, None)
}

/// A find row's Aa, W and .* toggles; true when one was clicked.
pub(crate) fn find_options(
    ui: &mut egui::Ui,
    case: &mut bool,
    word: &mut bool,
    regex: &mut bool,
) -> bool {
    let mut clicked = false;
    for (on, glyph, hover) in [
        (case, t("Aa"), t("Match case")),
        (word, "W", t("Whole word")),
        (regex, ".*", t("Regular expression")),
    ] {
        let r = square_button(ui, glyph, Some(*on));
        let color = ui.style().interact_selectable(&r, *on).text_color();
        let font = egui::TextStyle::Button.resolve(ui.style());
        (ui.painter()).text(
            r.rect.center(),
            egui::Align2::CENTER_CENTER,
            glyph,
            font,
            color,
        );
        if r.on_hover_text(hover).clicked() {
            *on = !*on;
            clicked = true;
        }
    }
    clicked
}

/// `icon_button`'s square and background, for something else painted on it.
fn square_button(ui: &mut egui::Ui, label: &str, on: Option<bool>) -> egui::Response {
    let side = button_height(ui);
    let (rect, r) = ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let v = match on {
            Some(true) => ui.style().interact_selectable(&r, true),
            _ => *ui.style().interact(&r),
        };
        ui.painter().rect(
            rect.expand(v.expansion),
            v.corner_radius,
            v.weak_bg_fill,
            v.bg_stroke,
            egui::StrokeKind::Inside,
        );
    }
    named(r, label, on)
}

/// An icon in a button one line of text tall, with room around it.
fn icon_size(ui: &egui::Ui) -> f32 {
    (button_height(ui) * 0.75).round()
}

/// A text button with an icon before the text, tinted as the text.
fn icon_text<'a>(ui: &egui::Ui, icon: Icon, text: impl Into<egui::WidgetText>) -> egui::Button<'a> {
    let image = icon.image(ui.ctx(), icon_size(ui));
    egui::Button::new((image, text.into())).image_tint_follows_text_color(true)
}

/// A menu's row with its icon in front, as the Mac's menus have them. None leaves the
/// icon's room empty, so the row's text stays in line with its neighbours'.
pub(crate) fn menu_item<'a>(ui: &egui::Ui, icon: Option<Icon>, text: &str) -> egui::Button<'a> {
    match icon {
        Some(icon) => icon_text(ui, icon, text.to_owned()),
        None => {
            let blank = (icon::X.image(ui.ctx(), icon_size(ui))).tint(Color32::TRANSPARENT);
            egui::Button::new((blank, text.to_owned()))
        }
    }
}

/// A submenu's row: its icon and name, the icon in the text's colour.
pub(crate) fn menu_title(ui: &egui::Ui, icon: Icon, text: &str) -> (egui::Image<'static>, String) {
    let image = (icon.image(ui.ctx(), icon_size(ui))).tint(ui.visuals().text_color());
    (image, text.to_owned())
}

/// An icon on its own in a label's place, in the text's colour unless given one.
fn icon_label(ui: &mut egui::Ui, icon: Icon, color: Option<Color32>) -> egui::Response {
    let size = icon_size(ui);
    let (rect, r) =
        ui.allocate_exact_size(egui::vec2(size, button_height(ui)), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        icon.paint(ui, rect, size, color.unwrap_or(ui.visuals().text_color()));
    }
    r
}

/// Radius of a status dot: drawn, not a "●" glyph, which a CJK font makes big.
const DOT: f32 = 3.0;

fn dot(ui: &mut egui::Ui, color: Color32) -> egui::Response {
    let size = egui::vec2(2.0 * DOT, button_height(ui));
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), DOT, color);
    r
}

/// A tab heading, as `selectable_label` draws one, with an optional dot after the text:
/// ORANGE for unsaved edits, BLUE for something set inside.
fn tab_label(
    ui: &mut egui::Ui,
    selected: bool,
    text: impl Into<egui::WidgetText>,
    dot: Option<Color32>,
) -> egui::Response {
    let pad = ui.spacing().button_padding;
    let wrap = Some(egui::TextWrapMode::Extend);
    let galley = text
        .into()
        .into_galley(ui, wrap, f32::INFINITY, egui::TextStyle::Button);
    let dotted = dot.map_or(0.0, |_| 2.0 * DOT + pad.x);
    let width = galley.size().x + dotted + 2.0 * pad.x;
    let size = egui::vec2(width, button_height(ui));
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click());
    let label = galley.text().to_owned();
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, &label)
    });
    if ui.is_rect_visible(rect) {
        let v = ui.style().interact_selectable(&r, selected);
        if selected || r.hovered() || r.highlighted() || r.has_focus() {
            let back = rect.expand(v.expansion);
            let stroke = v.bg_stroke;
            (ui.painter()).rect(
                back,
                v.corner_radius,
                v.weak_bg_fill,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        let top = rect.center().y - galley.size().y / 2.0;
        let color = v.text_color();
        ui.painter()
            .galley(egui::pos2(rect.left() + pad.x, top), galley, color);
        if let Some(c) = dot {
            let center = egui::pos2(rect.right() - pad.x - DOT, rect.center().y);
            ui.painter().circle_filled(center, DOT, c);
        }
    }
    r
}

/// A pop-up button as the Mac draws one: the two chevrons at its end say it opens a
/// list to pick from, where a triangle says a menu of actions.
fn combo(id: impl egui::AsIdSalt) -> egui::ComboBox {
    egui::ComboBox::from_id_salt(id).icon(|ui, rect, visuals, _| {
        icon::CHEVRONS.paint(ui, rect, 12.0, visuals.text_color());
    })
}

/// `Button::selectable`, to be added to `ui` next. egui lays a choice with no frame (not
/// picked, not pointed at) out with the frame's inner margin alone, a stroke short on
/// each side of one that has its frame: here, where an idle button has an edge, pointing
/// at a choice or picking it moved its text and whatever followed it. So this one always
/// has its frame, unseen while it's neither.
pub(crate) fn selectable<'a>(
    ui: &egui::Ui,
    on: bool,
    atoms: impl egui::IntoAtoms<'a>,
) -> egui::Button<'a> {
    let button = egui::Button::selectable(on, atoms).frame_when_inactive(true);
    // As the button will ask of the frame before, to pick its style.
    let idle = (ui.ctx().read_response(ui.next_auto_id()))
        .is_none_or(|r| r.widget_state() == egui::widget_style::WidgetState::Inactive);
    if on || !idle {
        return button;
    }
    let edge = ui.visuals().widgets.inactive.bg_stroke.width;
    button
        .fill(Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(edge, Color32::TRANSPARENT))
}

/// `Ui::selectable_label`, through `selectable`.
pub(crate) fn selectable_label<'a>(
    ui: &mut egui::Ui,
    on: bool,
    atoms: impl egui::IntoAtoms<'a>,
) -> egui::Response {
    let button = selectable(ui, on, atoms);
    ui.add(button)
}

/// `Ui::selectable_value`, through `selectable`.
fn selectable_value<'a, T: PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    value: T,
    atoms: impl egui::IntoAtoms<'a>,
) -> egui::Response {
    let mut r = selectable_label(ui, *current == value, atoms);
    if r.clicked() && *current != value {
        *current = value;
        r.mark_changed();
    }
    r
}

/// A segmented control, as the Mac draws a choice between a few views of one thing: the
/// choices in one trough, the chosen one raised. The whole is a button's height. What's
/// selected inside draws raised rather than in the accent colour.
fn segmented<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    // Translucent, so it reads on the sidebar's fill as on a panel's.
    let (trough, raised) = match ui.visuals().dark_mode {
        true => (Color32::from_white_alpha(14), Color32::from_gray(98)),
        false => (Color32::from_black_alpha(16), Color32::WHITE),
    };
    let radius = ui.visuals().widgets.inactive.corner_radius;
    egui::Frame::new()
        .fill(trough)
        .corner_radius(radius)
        .inner_margin(2.0)
        .show(ui, |ui| {
            let text = ui.visuals().strong_text_color();
            let v = ui.visuals_mut();
            v.selection.bg_fill = raised;
            v.selection.stroke.color = text;
            let s = ui.spacing_mut();
            s.interact_size.y -= 4.0;
            s.button_padding.y = (s.button_padding.y - 2.0).max(0.0);
            s.item_spacing.x = 1.0;
            ui.horizontal(add).inner
        })
        .inner
}

/// `selectable_value` with `tab_label`'s dot: BLUE when `set`.
fn sub_tab<T: PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    value: T,
    text: impl Into<egui::WidgetText>,
    set: bool,
) -> egui::Response {
    let mut r = tab_label(ui, *current == value, text, set.then_some(BLUE));
    if r.clicked() && *current != value {
        *current = value;
        r.mark_changed();
    }
    r
}

/// Streams and RPCs go by icon; HTTP methods by name, as everywhere.
fn method_icon(m: &str) -> Option<Icon> {
    Some(match m {
        // Both ways at once.
        "WS" => icon::BOTH_WAYS,
        "SOCKETIO" => icon::LIGHTNING,
        "MQTT" => icon::RADIO,
        "NATS" => icon::SEND,
        "SSE" => icon::RSS,
        "GRAPHQL" => icon::GRAPH,
        // A remote procedure call.
        "GRPC" => icon::FUNCTION,
        _ => return None,
    })
}

/// For the method picker's list: the icon and name, or the HTTP method, in its colour.
fn method_item(ui: &mut egui::Ui, m: &str, on: bool) -> egui::Response {
    let text = RichText::new(method_name(m)).color(method_color(m));
    let item = match method_icon(m) {
        Some(i) => {
            let image = i.image(ui.ctx(), icon_size(ui)).tint(method_color(m));
            selectable(ui, on, (image, text))
        }
        None => selectable(ui, on, text),
    };
    ui.add(item)
}

/// The method picker, a combo box showing the method's icon before its name. `held`
/// while the request is out or its connection up: what's running is of this kind.
fn method_picker(ui: &mut egui::Ui, method: &mut String, held: bool) {
    ui.add_enabled_ui(!held, |ui| method_picker_ui(ui, method));
}

fn method_picker_ui(ui: &mut egui::Ui, method: &mut String) {
    let (size, color) = (icon_size(ui), method_color(method));
    // The name leaves room for the icon, painted on top: a combo box takes text only.
    let lead = match method_icon(method) {
        Some(_) => size + ui.spacing().icon_spacing,
        None => 0.0,
    };
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Button.resolve(ui.style());
    job.append(
        method_name(method),
        lead,
        egui::TextFormat::simple(font, color),
    );
    let r = combo("method")
        .selected_text(job)
        .width(110.0)
        // All 16 at once: at the default height the stream types scrolled away.
        .height(f32::INFINITY)
        .show_ui(ui, |ui| {
            for m in METHODS {
                // HTTP verbs above, the other kinds of request below.
                if *m == "GRAPHQL" {
                    ui.separator();
                }
                let on = *method == *m;
                if named(method_item(ui, m, on), method_name(m), Some(on)).clicked() {
                    (*m).clone_into(method);
                }
            }
        })
        .response
        .on_disabled_hover_text(t("Disconnect first"));
    if let Some(i) = method_icon(method) {
        let left = r.rect.left() + ui.spacing().button_padding.x;
        let at = egui::Rect::from_min_size(
            egui::pos2(left, r.rect.top()),
            egui::vec2(size, r.rect.height()),
        );
        i.paint(ui, at, size, color);
    }
}

/// The method in `cols` monospace columns, or its own width if wider, so the names after
/// it line up. Icons are named on hover.
fn method_badge(ui: &mut egui::Ui, m: &str, cols: usize) -> egui::Response {
    let size = egui::TextStyle::Small.resolve(ui.style()).size;
    let mono = egui::FontId::monospace(size);
    let color = method_color(m);
    let column = ui
        .painter()
        .layout_no_wrap(" ".repeat(cols), mono.clone(), color);
    let height = ui.text_style_height(&egui::TextStyle::Small);
    // Small text is too small for an icon.
    let side = (size * 1.4).round();
    let galley = match method_icon(m) {
        Some(_) => None,
        None => Some((ui.painter()).layout_no_wrap(short_method(m).to_owned(), mono, color)),
    };
    let own = galley.as_ref().map_or(side, |g| g.size().x);
    let width = column.size().x.max(own);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(width, height.max(side)), egui::Sense::hover());
    match (galley, method_icon(m)) {
        (Some(galley), _) => {
            let top = rect.center().y - galley.size().y / 2.0;
            ui.painter()
                .galley(egui::pos2(rect.left(), top), galley, color);
            resp
        }
        (None, Some(i)) => {
            let at = egui::Rect::from_min_size(rect.min, egui::vec2(side, rect.height()));
            i.paint(ui, at, side, color);
            resp.on_hover_text(method_name(m))
        }
        (None, None) => resp,
    }
}

fn method_color(m: &str) -> Color32 {
    crate::workbench::palette::method_rgb(m)
        .map_or(Color32::GRAY, |[r, g, b]| Color32::from_rgb(r, g, b))
}

fn status_color(status: u16) -> Color32 {
    let [r, g, b] = crate::workbench::palette::status_rgb(status);
    Color32::from_rgb(r, g, b)
}

#[cfg(test)]
mod ui_tests {
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    use super::*;
    use crate::script::TestResult;
    use crate::store::{HistoryEntry, State};
    use crate::workbench::log::{Log, LogFilter};
    use crate::workbench::mcp::reach;
    use crate::workbench::open::MAX_PARKED_RESPONSE;
    use crate::workbench::response::{LARGE_BODY, into_view};
    use crate::workbench::tasks::{Msg, Outgoing};

    fn workspace(name: &str) -> Workspace {
        let dir = std::env::temp_dir().join(format!("apitool-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Workspace::open(dir).unwrap()
    }

    fn harness(ws: Workspace) -> Harness<'static, App> {
        harness_sized(ws, [1200.0, 800.0])
    }

    /// In a window that size from its first frame: panes keep the sizes they first got.
    fn harness_sized(ws: Workspace, size: [f32; 2]) -> Harness<'static, App> {
        Harness::builder()
            .with_size(size)
            .build_eframe(|_| App::new(ws, "test".into()))
    }

    /// Set APITOOL_SHOTS=1 to dump what the test sees to /tmp/apitool-shots (needs a GPU).
    fn shot(h: &mut Harness<'_, App>, name: &str) {
        if std::env::var_os("APITOOL_SHOTS").is_none() {
            return;
        }
        std::fs::create_dir_all("/tmp/apitool-shots").unwrap();
        let img = h.render().unwrap();
        img.save(format!("/tmp/apitool-shots/{name}.png")).unwrap();
    }

    #[test]
    fn a_window_too_big_for_the_screen_is_maximized_once() {
        use egui::{ViewportCommand, ViewportId};
        // The default window as Windows placed it at 175% on 2038×1588 (the status bar went
        // under the taskbar), then on a 1080p monitor at 100%, where it fits.
        let outer = egui::Rect::from_min_size(egui::pos2(130.0, 124.0), egui::vec2(1164.0, 831.0));
        for (screen, too_big) in [([1164.0, 907.0], true), ([1920.0, 1080.0], false)] {
            let mut h = harness(workspace(&format!("fit-{too_big}")));
            let root = h.input_mut().viewports.get_mut(&ViewportId::ROOT).unwrap();
            (root.outer_rect, root.monitor_size) = (Some(outer), Some(screen.into()));
            let maximize = |h: &Harness<'_, App>| {
                let out = &h.output().viewport_output[&ViewportId::ROOT];
                out.commands.contains(&ViewportCommand::Maximized(true))
            };
            h.step();
            assert_eq!(maximize(&h), too_big, "{screen:?}");
            // Un-maximized again by the user: left that way.
            h.step();
            assert!(!maximize(&h), "{screen:?}");
        }
        // Started again with that un-maximized window saved: it comes back as it was, not
        // maximized (and zoomed up from its first frame) on every start.
        let mut h = harness(workspace("fit-saved"));
        h.state_mut().window = Some(WindowSettings {
            inner_size_points: Some(WINDOW_SIZE.into()),
            ..Default::default()
        });
        let root = h.input_mut().viewports.get_mut(&ViewportId::ROOT).unwrap();
        (root.outer_rect, root.monitor_size) = (Some(outer), Some([1164.0, 907.0].into()));
        h.step();
        let out = &h.output().viewport_output[&ViewportId::ROOT];
        assert!(!out.commands.contains(&ViewportCommand::Maximized(true)));
    }

    /// `.window.ron` in memory.
    #[derive(Default)]
    struct Stored(HashMap<String, String>);

    impl eframe::Storage for Stored {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.into(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    #[test]
    fn window_settings_match_egui_winit() {
        // A field renamed upstream would go unread, and the window back at the maximized size.
        let (mut ours, mut theirs) = (Stored::default(), Stored::default());
        eframe::set_value(&mut ours, WINDOW_KEY, &WindowSettings::default());
        eframe::set_value(
            &mut theirs,
            WINDOW_KEY,
            &egui_winit::WindowSettings::default(),
        );
        assert_eq!(ours.0, theirs.0);
    }

    #[test]
    fn a_maximized_window_is_saved_with_its_size_from_before() {
        // As eframe saved them on the macOS VM: moved and resized, then zoomed.
        let normal = WindowSettings {
            inner_position_pixels: Some(egui::pos2(1440.0, 478.0)),
            outer_position_pixels: Some(egui::pos2(1440.0, 414.0)),
            inner_size_points: Some(egui::vec2(900.0, 600.0)),
            ..Default::default()
        };
        let zoomed = WindowSettings {
            inner_position_pixels: Some(egui::pos2(0.0, 124.0)),
            outer_position_pixels: Some(egui::pos2(0.0, 60.0)),
            maximized: true,
            inner_size_points: Some(egui::vec2(2240.0, 1108.0)),
            ..Default::default()
        };
        // eframe writes the window as it is, then calls save.
        fn save(app: &mut App, storage: &mut Stored, now: WindowSettings) -> WindowSettings {
            eframe::set_value(storage, WINDOW_KEY, &now);
            eframe::App::save(app, storage);
            eframe::get_value(storage, WINDOW_KEY).unwrap()
        }
        let mut storage = Stored::default();
        let mut h = harness(workspace("window-save"));
        // Maximized before the first save: the first start's size, placed by the system.
        let first = WindowSettings {
            maximized: true,
            inner_size_points: Some(WINDOW_SIZE.into()),
            ..Default::default()
        };
        assert_eq!(save(h.state_mut(), &mut storage, zoomed), first);
        assert_eq!(save(h.state_mut(), &mut storage, normal), normal);
        let back = WindowSettings {
            maximized: true,
            ..normal
        };
        assert_eq!(save(h.state_mut(), &mut storage, zoomed), back);
        let full = WindowSettings {
            fullscreen: true,
            maximized: false,
            ..zoomed
        };
        let back_full = WindowSettings {
            fullscreen: true,
            ..normal
        };
        assert_eq!(save(h.state_mut(), &mut storage, full), back_full);
        // Started again maximized, and never un-maximized: still the size from before.
        let mut h = harness(workspace("window-save-again"));
        eframe::set_value(&mut storage, WINDOW_KEY, &back);
        h.state_mut().restore_window(Some(&storage));
        assert_eq!(save(h.state_mut(), &mut storage, zoomed), back);
    }

    /// The button saying `label`, a shortcut beside it or not. By role: the shortcut list
    /// in the empty response pane says the same words.
    fn button<'h>(h: &'h Harness<'_, App>, label: &'h str) -> egui_kittest::Node<'h> {
        let by = egui_kittest::kittest::By::new().role(Role::Button);
        h.get(by.label_contains(label))
    }

    /// The nth text box, not counting the sidebar filter (there whenever the tree isn't
    /// empty), so the URL is 0 with a request open. The filter is told by its placeholder,
    /// which egui exposes only while it's empty.
    fn text_input<'h>(h: &'h Harness<'_, App>, nth: usize) -> egui_kittest::Node<'h> {
        h.get_all_by_role(Role::TextInput)
            .filter(|n| n.accesskit_node().placeholder() != Some(FILTER_HINT))
            .nth(nth)
            .unwrap()
    }

    fn type_into(h: &mut Harness<'_, App>, nth: usize, text: &str) {
        text_input(h, nth).click();
        h.run();
        text_input(h, nth).type_text(text);
        h.run();
    }

    /// Through the environment list, where New environment is.
    fn new_env(h: &mut Harness<'_, App>) {
        let list = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("No environment");
        h.get(list).click();
        h.run();
        h.get_by_label("New environment").click();
        h.run();
    }

    /// Secret values stay hidden in the environment editor and the Variables panel until
    /// the eye shows them: the screen may be shared. Shared values show as they are.
    #[test]
    fn secret_values_are_masked_until_the_eye_shows_them() {
        let ws = workspace("env-masked");
        let (shared, secret) = (
            KeyValue::new("host", "api.local"),
            KeyValue::new("token", "s3cr3t"),
        );
        ws.save_env(Some("prod"), &[shared], &[secret]).unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.set_env(Some("prod".into()));
        h.state_mut().wb.quick_look = true;
        h.run();
        let seen = |h: &Harness<'_, App>, v: &str| {
            (h.get_all_by_role(Role::TextInput))
                .any(|n| n.accesskit_node().value().as_deref() == Some(v))
        };
        assert!(seen(&h, "api.local") && !seen(&h, "s3cr3t"), "the panel");
        h.get_by_label("Show secret values").click();
        h.run();
        assert!(seen(&h, "s3cr3t"));
        h.get_by_label("Show secret values").click();
        h.state_mut().open_env_editor(Some("prod".into()), &[]);
        h.run();
        assert!(!seen(&h, "s3cr3t"), "the editor");
        // Its own eye, over the panel's.
        h.get_all_by_label("Show secret values")
            .last()
            .unwrap()
            .click();
        h.run();
        assert!(seen(&h, "s3cr3t"));
    }

    /// Any environment is edited from the list without switching to it; the sidebar's +
    /// beside Globals read as "add a global".
    #[test]
    fn an_environment_is_edited_from_the_list_without_switching() {
        let ws = workspace("env-list");
        for name in ["dev", "prod"] {
            ws.save_env(Some(name), &[], &[]).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        assert!(
            h.query_by_label("New environment").is_none(),
            "only in the list"
        );
        let list = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("No environment");
        h.get(list).click();
        h.run();
        h.get_by_label("Edit prod").click();
        h.run();
        let editing = h.state().wb.env_editor.as_ref().map(|e| e.env.clone());
        assert_eq!(editing, Some(Some("prod".into())));
        assert_eq!(h.state().wb.active_env, None);
    }

    #[test]
    fn new_environment_variable_resolves_in_the_url() {
        let mut h = harness(workspace("env"));
        h.run();
        shot(&mut h, "01-empty");
        // Keyboard only: Enter is OK in every dialog, Escape cancels.
        new_env(&mut h);
        type_into(&mut h, 0, "dev");
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none());
        assert!(
            h.state().wb.env_editor.is_some(),
            "the same Enter must not also save and close the new editor"
        );
        shot(&mut h, "02-env-editor");
        type_into(&mut h, 0, "host");
        let addr = crate::http::tests::echo_server();
        let host = addr.trim_end_matches("/users").to_owned();
        type_into(&mut h, 1, &host);
        shot(&mut h, "03-env-typed");
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.env_editor.is_none());
        assert_eq!(h.state().wb.vars.get("host"), Some(&host));

        button(&h, "New collection").click();
        h.run();
        h.key_press(Key::Escape);
        h.run();
        assert!(h.state().wb.dialog.is_none() && h.state().wb.tree.is_empty());

        // The toolbar's, not the one in the empty tree.
        h.get_all_by_label("New request").next().unwrap().click();
        h.run();
        type_into(&mut h, 0, "r1");
        h.key_press(Key::Enter);
        h.run();
        // The URL bar is the first text field of the request editor.
        type_into(&mut h, 0, "{{host}}/x");
        assert_eq!(h.state().wb.open.as_ref().unwrap().draft.url, "{{host}}/x");
        assert!(h.query_by_label_contains("Undefined").is_none());
        h.get_by_label("Send").click();
        wait(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        shot(&mut h, "04-sent");
        let shown = h.state().wb.response.as_ref().unwrap();
        let view = shown.result.as_ref().expect("request should succeed");
        assert!(
            view.text.to_lowercase().starts_with("get /x http/1.1"),
            "{}",
            view.text
        );
        // The Timeline shows the URL with the variable filled in, as it went out.
        h.get_by_label("Timeline").click();
        h.run();
        shot(&mut h, "45-timeline");
        let sent = format!("> GET http://{host}/x\n");
        assert!(h.query_by_label_contains(&sent).is_some(), "no {sent:?}");
    }

    #[test]
    fn new_environment_opens_ready_to_type_and_never_drops_variables() {
        let mut h = harness(workspace("env-keys"));
        h.run();
        new_env(&mut h);
        type_into(&mut h, 0, "dev");
        h.get_by_label("Create").click();
        h.run();
        // No click needed: the editor opens with the key field focused. One char per
        // frame, as a physical keyboard delivers them.
        let typed = |h: &mut Harness<'_, App>, text: &str| {
            for c in text.chars() {
                h.event(egui::Event::Text(c.to_string()));
                h.step();
            }
            h.run();
        };
        typed(&mut h, "host");
        h.key_press(Key::Tab);
        h.run();
        // The value through an IME, the way Windows TSF delivers committed text.
        for c in "abc".chars() {
            let c = c.to_string();
            h.event(egui::Event::Ime(egui::ImeEvent::Preedit {
                text: c.clone(),
                active_range_chars: None,
            }));
            h.step();
            h.event(egui::Event::Ime(egui::ImeEvent::Commit(c)));
            h.step();
        }
        // Ctrl+S saves the environment, not the request behind the editor.
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        assert!(h.state().wb.env_editor.is_none());
        assert_eq!(
            h.state().wb.vars.get("host").map(String::as_str),
            Some("abc")
        );

        // Close never silently throws typed variables away.
        h.get_by_label("Edit").click();
        h.run();
        typed(&mut h, "tmp");
        h.get_by_label("Close").click();
        h.run();
        assert!(h.state().wb.env_editor.is_some(), "first Close only warns");
        h.get_by_label("Discard changes").click();
        h.run();
        assert!(h.state().wb.env_editor.is_none());
        assert!(!h.state().wb.vars.contains_key("tmp"));
    }

    /// The VDI case: WPAD found an intranet page, so requests go out directly. Network
    /// settings say why, not that Windows' script "will be used".
    #[test]
    fn network_settings_say_why_the_system_script_was_skipped() {
        let mut h = harness(workspace("pac-skipped"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut clients = rt.block_on(net::build_client(Default::default())).unwrap();
        let why = "The system's proxy script http://wpad/wpad.dat can't be used, so requests go \
                   out directly (as in a browser).\nPAC script: not JavaScript";
        clients.note = Some(why.into());
        let client = tokio::sync::OnceCell::new_with(Some(Ok(clients)));
        h.state_mut().wb.client = std::sync::Arc::new(client);
        (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, SettingsTab::Network);
        h.run();
        assert!(h.query_by_label(why).is_some());
        // Another mode picked in the dialog: its own hint, as the note is about System.
        h.get_by_label("None").click();
        h.run();
        assert!(h.query_by_label(why).is_none());
        assert!(
            h.query_by_label("Connect directly, ignoring OS settings.")
                .is_some()
        );
    }

    /// The status bar's proxy opens Settings at Network. What's picked there goes out only
    /// on Apply: a proxy URL half typed is never used, and closing (Close, Escape, a click
    /// outside) drops the rest, saying so, instead of switching the network unasked.
    #[test]
    fn network_is_a_settings_tab_applied_only_on_apply() {
        let mut h = harness(workspace("network-tab"));
        h.run();
        h.get_by_label("System proxy").click();
        h.run();
        assert!(h.state().wb.settings && h.state().wb.settings_tab == SettingsTab::Network);
        shot(&mut h, "settings-network");
        h.get_by_label("None").click();
        h.run();
        assert_eq!(
            h.state().wb.network.proxy,
            ProxyMode::System,
            "not before Apply"
        );
        // Beside Close, the dialog's; under the default headers it read as theirs.
        let row = |l: &str| h.get_by_label(l).rect().center().y;
        assert_eq!(row("Apply"), row("Close"));
        h.get_by_label("Apply").click();
        h.run();
        assert_eq!(h.state().wb.network.proxy, ProxyMode::None);
        // Applying builds the clients off the UI thread and says so when done: wait, or its
        // word lands after Close's below (CI on Linux saw "Network settings applied").
        wait_live(&mut h, |app| app.wb.status.contains("applied"));
        h.get_by_label("Manual").click();
        h.run();
        h.get_by_label("Close").click();
        h.run();
        assert!(!h.state().wb.settings);
        assert_eq!(
            h.state().wb.network.proxy,
            ProxyMode::None,
            "Close drops it"
        );
        assert!(
            h.state().wb.status.contains("not applied"),
            "{}",
            h.state().wb.status
        );
        h.state_mut().wb.settings = true;
        h.run();
        assert!(
            h.get_by_label("None").accesskit_node().toggled()
                == Some(egui::accesskit::Toggled::True),
            "reopened, it shows what's in use"
        );
    }

    /// A Settings combo says what it sets beside it: its choices alone ("Check every day",
    /// "Claude Code") left the question to guess.
    #[test]
    fn settings_combos_say_what_they_set() {
        let mut h = harness(workspace("settings-labels"));
        h.state_mut().wb.settings = true;
        for (tab, label) in [
            (SettingsTab::Updates, "Check for updates"),
            (SettingsTab::Mcp, "Client"),
        ] {
            h.state_mut().wb.settings_tab = tab;
            h.run();
            // The environment picker behind the dialog is a combo too.
            let label = h.get_by_label(label).rect();
            let beside = (h.get_all_by_role(Role::ComboBox))
                .map(|c| c.rect())
                .any(|c| {
                    (c.center().y - label.center().y).abs() < 4.0
                        && (0.0..24.0).contains(&(c.left() - label.right()))
                });
            assert!(beside, "{label:?}");
        }
    }

    /// Every dialog's footer reads the same way: its actions, then Close, from the left;
    /// what deletes for good stands apart at the right. Settings had Close at the right
    /// end, the cookie jar's Clear all sat against Close.
    #[test]
    fn dialog_footers_read_the_same_way() {
        let ws = workspace("footers");
        ws.save_env(Some("dev"), &[KeyValue::new("host", "h")], &[])
            .unwrap();
        let mut h = harness(ws);
        let rect = |h: &Harness<'_, App>, l: &str| h.get_by_label(l).rect();
        (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, SettingsTab::Network);
        h.run();
        let (apply, close, first_tab) = (rect(&h, "Apply"), rect(&h, "Close"), rect(&h, "General"));
        // The first tab sits 2 px inside its segmented control, whose edge is the content's.
        assert!((apply.left() - first_tab.left()).abs() <= 2.0 && apply.right() < close.left());
        h.state_mut().wb.settings = false;

        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        h.run();
        let order = ["Save", "Duplicate…", "Copy as Postman environment", "Close"];
        let lefts: Vec<_> = order.iter().map(|l| rect(&h, l).left()).collect();
        assert!(lefts.is_sorted(), "{lefts:?}");
        assert!(rect(&h, "Delete environment").left() > rect(&h, "Close").right() + 40.0);
        h.state_mut().wb.env_editor = None;

        let url = reqwest::Url::parse("http://a.test/").unwrap();
        h.state().wb.cookies.set(&url, "sid", "1").unwrap();
        h.state_mut().wb.cookie_manager = true;
        h.run();
        assert!(rect(&h, "Clear all").left() > rect(&h, "Close").right() + 40.0);
    }

    #[test]
    fn deleting_an_environment_asks_first() {
        let ws = workspace("env-delete");
        ws.save_env(Some("dev"), &[KeyValue::new("host", "h")], &[])
            .unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.set_env(Some("dev".into()));
        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        h.run();
        h.get_by_label("Delete environment").click();
        h.run();
        assert!(
            h.query_by_label_contains("Delete the environment \"dev\"")
                .is_some()
        );
        // Escape is the question's: the editor under it stays.
        h.key_press(Key::Escape);
        h.run();
        assert!(h.state().wb.dialog.is_none() && h.state().wb.env_editor.is_some());
        assert!(h.state().wb.envs.contains(&"dev".to_owned()));
        h.get_by_label("Delete environment").click();
        h.run();
        button(&h, "Delete dev").click();
        h.run();
        assert!(h.state().wb.env_editor.is_none());
        assert!(!h.state().wb.envs.contains(&"dev".to_owned()));
        assert_eq!(h.state().wb.active_env, None, "no longer active");
    }

    #[test]
    fn an_environment_copies_for_postman_as_the_editor_shows_it() {
        let ws = workspace("env-postman");
        let (host, token) = (KeyValue::new("host", "h"), KeyValue::new("token", "s"));
        ws.save_env(
            Some("dev"),
            std::slice::from_ref(&host),
            std::slice::from_ref(&token),
        )
        .unwrap();
        let mut h = harness(ws);
        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        h.run();
        // Typed into the blank row the editor opens on, not saved.
        for c in "port".chars() {
            h.event(egui::Event::Text(c.into()));
            h.step();
        }
        h.key_press(Key::Tab);
        h.event(egui::Event::Text("8443".into()));
        h.run();
        shot(&mut h, "96-env-postman");
        h.get_by_label("Copy as Postman environment").click();
        // The frame that handles the click is the one whose output carries the copy.
        let copied = (0..4).find_map(|_| {
            h.step();
            (h.output().platform_output.commands.iter()).find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
        });
        let Ok(crate::postman::Import::Environment {
            name,
            shared,
            secret,
        }) = apitool_core::import::parse(&copied.expect("nothing copied"))
        else {
            panic!("not a Postman environment");
        };
        let port = KeyValue::new("port", "8443");
        assert_eq!(
            (name.as_str(), shared, secret),
            ("dev", vec![host, port], vec![token])
        );
        h.run();
        assert_eq!(h.state().wb.status, "Copied dev as a Postman environment");
        assert!(
            h.state().wb.env_editor.is_some(),
            "copying doesn't close the editor"
        );
    }

    #[test]
    fn folder_variables_reach_the_requests_inside_without_touching_their_edits() {
        let ws = workspace("folder");
        let dir = ws.create_folder(&ws.collections(), "api").unwrap();
        let path = ws.create_request(&dir, "r").unwrap();
        let req = Request {
            url: "{{base}}/x".into(),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
        let mut h = harness(ws);
        h.run();
        h.get_by_label("api").click();
        h.run();
        h.get_by_label("r").click();
        h.run();
        h.get_by_label_contains("Undefined: base");
        // The environment's value only stands in until the collection sets its own: set
        // where the request lives, that one is meant for it.
        let env = [KeyValue::new("base", "http://127.0.0.1:1")];
        h.state().wb.ws.save_env(Some("dev"), &env, &[]).unwrap();
        h.state_mut().wb.set_env(Some("dev".into()));
        h.run();
        assert!(h.query_by_label_contains("Undefined").is_none());
        let draft = KeyValue::new("X-Draft", "1");
        h.state_mut()
            .wb
            .open
            .as_mut()
            .unwrap()
            .draft
            .headers
            .push(draft.clone());

        // The tree's "api", drawn before the breadcrumb's.
        h.get_all_by_label("api").next().unwrap().click_secondary();
        h.run();
        shot(&mut h, "71-folder-menu");
        // A top-level folder is a collection, and its menu says so.
        h.get_by_label("Collection settings…").click();
        h.run();
        // Opens ready to type, like the environment editor.
        for c in "base".chars() {
            h.event(egui::Event::Text(c.to_string()));
            h.step();
        }
        h.key_press(Key::Tab);
        h.run();
        let host = crate::http::tests::echo_server();
        h.event(egui::Event::Text(
            host.trim_end_matches("/users").to_owned(),
        ));
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();

        let ed = h.state().wb.folder_editor().unwrap();
        assert!(ed.folder == ed.saved, "saved, and the page stays");
        h.get_by_label("Close the folder settings").click();
        h.run();
        assert!(h.query_by_label_contains("Undefined").is_none());
        let open = h.state().wb.open.as_ref().unwrap();
        assert!(open.draft.headers.contains(&draft), "unsaved edits kept");
        let base = h.state().wb.all_vars()["base"].clone();
        assert!(!base.ends_with(":1"), "the collection's base wins: {base}");
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        let shown = h
            .state()
            .wb
            .response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert!(
            shown.text.to_lowercase().starts_with("get /x "),
            "{}",
            shown.text
        );
    }

    #[test]
    fn tabs_keep_unsaved_edits_and_ask_only_when_closing() {
        let ws = workspace("tabs");
        for name in ["a", "b", "c"] {
            ws.create_request(&ws.collections(), name).unwrap();
        }
        let b = ws.request_path("b").unwrap();
        let mut h = harness(ws);
        h.run();
        let tabs = |h: &Harness<'_, App>| -> Vec<String> {
            let name = |t: &Tab| h.state().wb.name_of(&t.path);
            h.state().wb.tabs.iter().map(name).collect()
        };
        h.get_by_label("a").click();
        h.run();
        // A plain click previews: the next one reuses the tab instead of piling them up.
        h.get_all_by_label("b").next().unwrap().click();
        h.run();
        assert_eq!(tabs(&h), ["b"]);
        // Editing keeps the tab, and switching away never interrupts with a dialog.
        type_into(&mut h, 0, "http://edited");
        h.get_all_by_label("c").next().unwrap().click();
        h.run();
        assert_eq!(tabs(&h), ["b", "c"]);
        assert!(h.state().wb.dialog.is_none());
        // Its tab keeps the unsaved dot while c is in front.
        assert_eq!(painted_dots(&h, ORANGE).len(), 1);
        h.get_all_by_label("b").last().unwrap().click();
        h.run();
        shot(&mut h, "13-tabs");
        assert_eq!(draft(&h).url, "http://edited");

        // Quitting must keep edits in background tabs too.
        h.get_all_by_label("c").last().unwrap().click();
        h.run();
        let kept: Vec<_> = h.state().wb.drafts().into_iter().map(|(p, _)| p).collect();
        assert_eq!(kept, std::slice::from_ref(&b));
        // Closing the edited tab asks, with it in front so Save saves what's shown.
        let close = egui_kittest::kittest::By::new()
            .role(Role::Button)
            .label("Close tab");
        h.get_all(close).next().unwrap().click();
        h.run();
        assert_eq!(draft(&h).url, "http://edited");
        h.get_by_label("Discard").click();
        h.run();
        assert_eq!(tabs(&h), ["c"]);
        assert_eq!(
            h.state().wb.ws.load_request(&b).unwrap().url,
            "",
            "file untouched"
        );
        // A clean tab closes without asking.
        h.key_press_modifiers(Modifiers::COMMAND, Key::W);
        h.run();
        assert!(h.state().wb.tabs.is_empty() && h.state().wb.open.is_none());
    }

    /// Quitting doesn't ask about unsaved edits: they are kept, a background tab's too,
    /// and the next start has them back as they were, still unsaved. A VDI session can end
    /// without a quit, so they are written a while after an edit as well.
    #[test]
    fn quitting_keeps_unsaved_edits_for_the_next_start() {
        let ws = workspace("drafts");
        for name in ["a", "b"] {
            ws.create_request(&ws.collections(), name).unwrap();
        }
        let (a, b) = (ws.request_path("a").unwrap(), ws.request_path("b").unwrap());
        let root = ws.root.clone();
        let mut h = harness(ws);
        h.run();
        h.get_by_label("a").click();
        h.run();
        type_into(&mut h, 0, "http://a-edited");
        h.get_all_by_label("b").next().unwrap().click();
        h.run();
        type_into(&mut h, 0, "http://b-edited");
        let urls = |drafts: Vec<(PathBuf, Request)>| -> Vec<(PathBuf, String)> {
            drafts.into_iter().map(|(p, r)| (p, r.url)).collect()
        };
        let both = [
            (a.clone(), "http://a-edited".to_owned()),
            (b.clone(), "http://b-edited".to_owned()),
        ];
        // The while after the edit, nearly over: written now, rather than frame after
        // frame drawn until the moment comes.
        h.state_mut().wb.drafts_due = Some(Instant::now() + Duration::from_millis(200));
        h.run();
        assert_eq!(urls(h.state().wb.ws.load_drafts()), both);

        type_into(&mut h, 0, "/more");
        let close = &mut h.input_mut().viewports;
        let root_view = close.entry(egui::ViewportId::ROOT).or_default();
        root_view.events.push(egui::ViewportEvent::Close);
        h.run();
        assert!(h.state().wb.dialog.is_none(), "quitting asks nothing");
        let more = "http://b-edited/more".to_owned();
        let kept = [both[0].clone(), (b.clone(), more.clone())];
        assert_eq!(urls(h.state().wb.ws.load_drafts()), kept);
        drop(h);

        let mut h = harness(Workspace::open(root.clone()).unwrap());
        h.run();
        assert_eq!(draft(&h).url, more);
        assert!(h.state().wb.open.as_ref().unwrap().dirty());
        assert_eq!(
            h.state().wb.ws.load_request(&b).unwrap().url,
            "",
            "file untouched"
        );
        h.get_all_by_label("a").last().unwrap().click();
        h.run();
        assert_eq!(draft(&h).url, "http://a-edited");
        // Saved, a request's edits are no longer kept; the other's still are.
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        h.state_mut().wb.keep_drafts();
        assert_eq!(urls(h.state().wb.ws.load_drafts()), [(b, more)]);
    }

    /// A preview tab in use is kept as a normal one: the next request clicked took the
    /// place of a connected stream's tab, the stream going on with no tab to reach it by.
    #[test]
    fn a_connected_stream_keeps_its_tab() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Ok(mut ws) = tungstenite::accept(s) else {
                        return;
                    };
                    while ws.read().is_ok() {}
                });
            }
        });
        let ws = workspace("stream-tab");
        let socket = ws.create_request(&ws.collections(), "socket").unwrap();
        let req = Request {
            method: "WS".into(),
            url: format!("ws://{addr}/"),
            ..Default::default()
        };
        ws.save_request(&socket, &req).unwrap();
        let other = ws.create_request(&ws.collections(), "other").unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.activate(socket.clone(), false);
        h.run();
        assert!(h.state().wb.tabs[0].preview, "a plain click previews");
        h.get_by_label("Connect").click();
        wait_live(&mut h, |app| app.wb.stream.as_ref().is_some_and(|s| s.live));
        h.state_mut().wb.activate(other.clone(), false);
        h.run();
        let tabs: Vec<_> = h.state().wb.tabs.iter().map(|t| t.path.clone()).collect();
        assert_eq!(tabs, [socket, other]);
    }

    /// The sidebar's separator stops where its buttons would be cut off: dragged to egui's
    /// 96 px, Quick look and Run all were gone, half an environment name with them.
    #[test]
    fn the_sidebar_is_never_narrower_than_its_buttons() {
        let mut h = with_request("sidebar-min");
        let edge = |h: &Harness<'_, App>| {
            let id = egui::Id::new("sidebar");
            egui::PanelState::load(&h.ctx, id)
                .unwrap()
                .outer_rect
                .right()
        };
        let from = egui::pos2(edge(&h), 400.0);
        h.drag_at(from);
        h.run();
        h.hover_at(from - egui::vec2(12.0, 0.0));
        h.run();
        h.hover_at(egui::pos2(10.0, 400.0));
        h.run();
        h.drop_at(egui::pos2(10.0, 400.0));
        h.run();
        h.run();
        let right = edge(&h);
        assert!(right < 300.0, "dragged narrower: {right}");
        shot(&mut h, "sidebar-narrowest");
        for label in ["Quick look", "Environment colour", "Run all collections"] {
            let button = h.get_by_label(label).rect();
            assert!(button.right() <= right, "{label} {button:?} past {right}");
        }
    }

    /// Tabs that don't fit have no scroll bar under them, a stripe through the title bar,
    /// but stay in reach: the one picked is brought into view, a mouse wheel's (vertical)
    /// turn moves the strip, and the list at its end opens any of them.
    #[test]
    fn tabs_that_dont_fit_stay_in_reach_without_a_scroll_bar() {
        let ws = workspace("tabstrip");
        let dir = ws.collections();
        let names: Vec<String> = (0..12)
            .map(|i| format!("a request with a long name {i:02}"))
            .collect();
        let paths: Vec<PathBuf> = (names.iter())
            .map(|n| ws.create_request(&dir, n).unwrap())
            .collect();
        let mut h = harness(ws);
        h.run();
        assert!(
            h.query_by_label("Open tabs").is_none(),
            "nothing to list yet"
        );
        for p in &paths {
            h.state_mut().wb.activate(p.clone(), true);
            h.run();
        }
        h.run();
        let left = egui::PanelState::load(&h.ctx, egui::Id::new("sidebar"))
            .unwrap()
            .outer_rect
            .right();
        let right = h.get_by_label("Open tabs").rect().left();
        // The tree's label comes first, then the tab's.
        let tab =
            |h: &Harness<'_, App>, i: usize| h.get_all_by_label(&names[i]).nth(1).unwrap().rect();
        let shown = |h: &Harness<'_, App>, i: usize| {
            let r = tab(h, i);
            r.left() >= left - 1.0 && r.right() <= right + 1.0
        };
        shot(&mut h, "43-tab-strip");
        assert!(
            shown(&h, 11),
            "the last opened: {:?} in {left}..{right}",
            tab(&h, 11)
        );
        assert!(!shown(&h, 0), "the first is scrolled out");

        h.hover_at(tab(&h, 11).center());
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 5000.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        });
        // Scrolling is animated.
        for _ in 0..60 {
            h.step();
        }
        assert!(shown(&h, 0), "wheeled to the start: {:?}", tab(&h, 0));
        assert!(!shown(&h, 11));

        h.get_by_label("Open tabs").click();
        h.run();
        // The list's row comes after the tree's and the tab's.
        h.get_all_by_label(&names[5]).last().unwrap().click();
        for _ in 0..60 {
            h.step();
        }
        assert_eq!(h.state().wb.open.as_ref().unwrap().path, paths[5]);
        assert!(shown(&h, 5), "picked from the list: {:?}", tab(&h, 5));
        assert!(h.query_by_label("Open tabs").is_some());
    }

    #[test]
    fn the_tab_menu_closes_in_bulk_but_never_drops_edits() {
        let ws = workspace("tabmenu");
        let dir = ws.collections();
        let paths: HashMap<&str, PathBuf> = (["a", "b", "c", "d"].into_iter())
            .map(|name| (name, ws.create_request(&dir, name).unwrap()))
            .collect();
        let mut h = harness(ws);
        h.run();
        for name in ["a", "b", "c", "d", "b"] {
            h.state_mut().wb.activate(paths[name].clone(), true);
            h.run();
        }
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://edited".into();
        h.run();
        let tabs = |h: &Harness<'_, App>| -> Vec<String> {
            let name = |t: &Tab| h.state().wb.name_of(&t.path);
            h.state().wb.tabs.iter().map(name).collect()
        };
        // The tree's label comes first, then the tab's (the active one's title is a third).
        let menu = |h: &mut Harness<'_, App>, tab: &str, item: &str| {
            h.get_all_by_label(tab).nth(1).unwrap().click_secondary();
            h.run();
            shot(h, "42-tab-menu");
            // A shortcut is part of its button's label.
            h.get(egui_kittest::kittest::By::new().label_contains(item))
                .click();
            h.run();
        };
        menu(&mut h, "c", "Close tabs to the right");
        assert_eq!(tabs(&h), ["a", "b", "c"]);
        // Bulk closing never asks, so the edited tab stays and the status bar says why.
        menu(&mut h, "c", "Close other tabs");
        assert_eq!(tabs(&h), ["b", "c"]);
        assert!(h.state().wb.dialog.is_none());
        assert_eq!(h.state().wb.status, "1 tab with unsaved edits left open");
        menu(&mut h, "c", "Duplicate request");
        assert!(tabs(&h).contains(&"c copy".to_owned()), "{:?}", tabs(&h));
        menu(&mut h, "c copy", "Close all tabs");
        assert_eq!(tabs(&h), ["b"]);
        assert_eq!(draft(&h).url, "http://edited");

        // Closed tabs come back newest first, each where it was.
        let reopen = |h: &mut Harness<'_, App>| {
            h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
            h.run();
        };
        reopen(&mut h);
        assert_eq!(tabs(&h), ["b", "c"]);
        menu(&mut h, "c", "Reopen closed tab");
        assert_eq!(tabs(&h), ["b", "c copy", "c"]);
        reopen(&mut h);
        assert_eq!(tabs(&h), ["a", "b", "c copy", "c"]);
        assert_eq!(h.state().wb.open.as_ref().unwrap().path, paths["a"]);
        // A request deleted since is passed over for the tab closed before it.
        h.state_mut().wb.activate(paths["c"].clone(), false);
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::W);
        h.run();
        h.state().wb.ws.delete(&paths["c"]).unwrap();
        reopen(&mut h);
        assert_eq!(tabs(&h), ["a", "b", "c copy", "d"]);
    }

    #[test]
    fn path_variables_appear_with_the_url_and_take_values() {
        let mut h = with_request("pathvars");
        type_into(&mut h, 0, "{{host}}/users/:id");
        assert!(h.query_by_label("Params (1)").is_some());
        // The name follows the URL; the field after it is the value.
        let inputs = h.get_all_by_role(Role::TextInput);
        let inputs = inputs.filter(|n| n.accesskit_node().placeholder() != Some(FILTER_HINT));
        let key = (inputs.map(|n| n.value()))
            .position(|v| v.as_deref() == Some("id"))
            .expect("a row for :id");
        type_into(&mut h, key + 1, "{{uid}}");
        shot(&mut h, "43-path-variables");
        assert_eq!(draft(&h).path_vars, [KeyValue::new("id", "{{uid}}")]);
        assert_eq!(
            draft(&h).url,
            "{{host}}/users/:id",
            "the URL keeps the name"
        );
        // Its value is resolved like the rest of the request.
        assert!(h.query_by_label("Undefined: uid").is_some());
    }

    #[test]
    fn side_by_side_puts_the_response_beside_the_request_and_is_kept() {
        let mut h = with_request("sidebyside");
        h.set_size(egui::vec2(1600.0, 900.0));
        h.run();
        h.run();
        let hint = "Press Send or Ctrl+Enter to see the response.";
        // Until something is sent, the response pane teaches the keys.
        assert!(
            h.query_by_label("Go to a request, folder or action")
                .is_some()
        );
        let rects =
            |h: &Harness<'_, App>| (h.get_by_label("Params").rect(), h.get_by_label(hint).rect());
        shot(&mut h, "44-side-by-side");
        let (p, r) = rects(&h);
        assert!(
            r.top() < p.top() && r.left() > p.right(),
            "side by side by default: {p:?} {r:?}"
        );
        // One place or the other, lit as laid out.
        let lit = |h: &Harness<'_, App>, label: &str| {
            button(h, label).accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
        };
        assert!(lit(&h, "Side by side") && !lit(&h, "Response below"));
        button(&h, "Response below").click();
        h.run();
        let (p, r) = rects(&h);
        assert!(
            r.top() > p.bottom(),
            "stacked: the response is under the request"
        );
        assert!(
            h.state().wb.ws.load_state().stacked,
            "kept for the next start"
        );
        assert!(!lit(&h, "Side by side") && lit(&h, "Response below"));
        button(&h, "Response below").click();
        h.run();
        assert!(lit(&h, "Response below"), "picked again, it stays below");

        // A narrow window stacks them whatever was picked.
        button(&h, "Side by side").click();
        h.run();
        h.set_size(egui::vec2(1200.0, 800.0));
        h.run();
        h.run();
        let (p, r) = rects(&h);
        assert!(h.state().wb.side_by_side);
        assert!(r.top() > p.bottom(), "narrow: stacked {p:?} {r:?}");
        let greyed =
            |h: &Harness<'_, App>| button(h, "Side by side").accesskit_node().is_disabled();
        assert!(greyed(&h), "lit but doing nothing looked broken");
        h.set_size(egui::vec2(1600.0, 900.0));
        h.run();
        h.run();
        let (p, r) = rects(&h);
        assert!(r.left() > p.right(), "wide again: side by side {p:?} {r:?}");
        assert!(!greyed(&h));
    }

    /// A workspace with one request `r` (and env `dev` with `host`), opened in the app.
    fn with_request(name: &str) -> Harness<'static, App> {
        with_request_sized(name, [1200.0, 800.0])
    }

    fn with_request_sized(name: &str, size: [f32; 2]) -> Harness<'static, App> {
        let ws = workspace(name);
        ws.create_request(&ws.collections(), "r").unwrap();
        ws.save_env(Some("dev"), &[KeyValue::new("host", "127.0.0.1:1")], &[])
            .unwrap();
        ws.save_state(&State {
            active_env: Some("dev".into()),
            ..Default::default()
        });
        let mut h = harness_sized(ws, size);
        h.run();
        h.get_by_label("r").click();
        h.run();
        h
    }

    fn draft<'h>(h: &'h Harness<'_, App>) -> &'h Request {
        &h.state().wb.open.as_ref().unwrap().draft
    }

    /// 11-02: in a script, VS Code's keys act on the script, ahead of the app's own that
    /// share them: ⌘/ comments instead of listing shortcuts, ⇧⌘K deletes the line
    /// instead of opening Switch (which ⌘K is, and egui matches ignoring Shift), ⌘F finds
    /// in the script. Out of the editor they are the app's again.
    #[test]
    fn script_editor_keys_come_before_the_apps() {
        let mut h = with_request("editor-keys");
        (h.state_mut().wb.req_tab, h.state_mut().wb.script_tab) =
            (ReqTab::Scripts, ScriptTab::Post);
        h.state_mut().wb.open.as_mut().unwrap().draft.tests = "a\nb".into();
        h.run();
        let id = egui::Id::new("tests-script");
        h.ctx.memory_mut(|m| m.request_focus(id));
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::Slash);
        h.run();
        assert_eq!(draft(&h).tests, "a\n// b");
        assert!(
            h.state().wb.dialog.is_none(),
            "⌘/ in a script isn't Shortcuts"
        );
        h.key_press_modifiers(SHIFT_COMMAND, Key::K);
        h.run();
        assert_eq!(draft(&h).tests, "a");
        assert!(
            h.state().wb.dialog.is_none(),
            "⇧⌘K in a script isn't Switch"
        );
        h.key_press_modifiers(Modifiers::ALT.plus(Modifiers::SHIFT), Key::ArrowUp);
        h.run();
        assert_eq!(draft(&h).tests, "a\na");
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        assert!(h.ctx.memory(|m| m.has_focus(id.with("find-query"))));
        h.get_by_label("Toggle replace").click();
        h.run();
        h.get_by_label("Replace all");
        shot(&mut h, "editor-find");
        h.get_by_label("Close").click();
        h.run();
        assert!(h.query_by_label("Toggle replace").is_none());
        // Focus elsewhere: ⌘/ is the app's again.
        h.ctx.memory_mut(|m| m.surrender_focus(id));
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::Slash);
        h.run();
        assert!(matches!(h.state().wb.dialog, Some(Dialog::Shortcuts)));
    }

    /// A newer release is pointed at from the status bar and offered in Settings; the
    /// same or an older one is no news. (Tests never check on a schedule: no GitHub.)
    #[test]
    fn a_newer_release_shows_in_the_status_bar_and_settings() {
        use crate::update::{CURRENT, Release};
        let mut h = harness(workspace("update"));
        h.run();
        let release = |version: &str| Release {
            version: version.into(),
            page: "https://example.test/notes".into(),
            archive: None,
        };
        h.state()
            .wb
            .tx
            .send(Msg::Latest(Ok(release("999.0.0"))))
            .unwrap();
        h.run();
        h.get_by_label("Update").click();
        h.run();
        assert!(h.state().wb.settings);
        h.get_by_label("999.0.0 is available");
        shot(&mut h, "update-available");
        assert!(
            h.query_by_label("Install").is_none(),
            "no build for this platform"
        );

        h.state()
            .wb
            .tx
            .send(Msg::Latest(Ok(release(CURRENT))))
            .unwrap();
        h.run();
        h.get_by_label(&format!("apitool {CURRENT} is the latest"));
        assert!(h.query_by_label("Update").is_none());
    }

    /// "Create a collection" was asked for by name: the sidebar's button makes a top-level
    /// folder, which is what a collection is here, and the dialog calls it that.
    #[test]
    fn new_collection_makes_a_top_level_folder() {
        let mut h = harness(workspace("collection"));
        h.run();
        button(&h, "New collection").click();
        h.run();
        assert_eq!(
            h.get_all_by_label("New collection").count(),
            2,
            "button and heading"
        );
        type_into(&mut h, 0, "Shop");
        h.key_press(Key::Enter);
        h.run();
        let shop = h.state().wb.ws.collections().join("Shop");
        let tree = &h.state().wb.tree;
        assert!(matches!(&tree[..], [Node::Folder { path, .. }] if *path == shop));
        shot(&mut h, "collection");
    }

    /// The git round trip with nothing to click: leaving the window (to commit) writes
    /// the workspace files, coming back reads what a pull changed, and when both sides
    /// changed the user picks.
    #[test]
    fn the_workspace_files_follow_the_window_in_and_out() {
        // Not "sync": that folder is the GitHub sync test's, wiped here if both run at once.
        let mut h = with_request("files-sync");
        let root = h.state().wb.ws.root.clone();
        // The request's file is named by its id, as its path is.
        let (file, env) = (
            h.state().wb.open.as_ref().unwrap().path.clone(),
            root.join("environments/dev.toml"),
        );
        let read = || std::fs::read_to_string(&file).unwrap();
        let focus = |h: &mut Harness<'_, App>, regained: bool| {
            h.event(egui::Event::WindowFocused(regained));
            h.run();
        };
        assert!(file.exists() && env.exists(), "written on start");

        type_into(&mut h, 0, "http://mine.test");
        h.state_mut().wb.save();
        focus(&mut h, false);
        assert!(read().contains("http://mine.test"));

        std::fs::write(&file, "url = 'http://pulled.test'\n").unwrap();
        std::fs::remove_file(&env).unwrap();
        focus(&mut h, true);
        assert_eq!(draft(&h).url, "http://pulled.test");
        assert!(h.state().wb.envs.is_empty(), "deleted by the pull");

        std::fs::write(&file, "url = 'http://theirs.test'\n").unwrap();
        type_into(&mut h, 0, "/ours");
        h.state_mut().wb.save();
        focus(&mut h, false);
        assert!(
            read().contains("theirs"),
            "nothing moves until the user picks"
        );
        h.get_by_label("Use the files").click();
        h.run();
        assert_eq!(draft(&h).url, "http://theirs.test");
        assert!(h.state().wb.dialog.is_none());
    }

    #[derive(Debug)]
    struct Dropped(PathBuf);

    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|e| e.to_string())
        }
    }

    /// Dropping Postman's export on the dialog is the whole import; what didn't come over
    /// stays listed until the user has read it.
    #[test]
    fn a_postman_file_dropped_on_the_dialog_is_imported() {
        let mut h = with_request("postman");
        // The multipart editor behind the dialog takes dropped files too, but not this one.
        let parts = Body::Multipart { parts: Vec::new() };
        h.state_mut().wb.open.as_mut().unwrap().draft.body = parts.clone();
        h.state_mut().wb.req_tab = ReqTab::Body;
        let file = h.state().wb.ws.root.join("shop.postman_collection.json");
        let shop = r#"{ "info": { "name": "Shop" }, "item": [
            { "name": "list", "request": { "method": "GET", "url": "{{base}}/items" } },
            { "name": "signed", "request": { "method": "GET", "url": "{{base}}/s",
                                             "auth": { "type": "asap", "asap": [] } } } ] }"#;
        std::fs::write(&file, shop).unwrap();
        // The toolbar's, drawn before the empty tree's.
        h.get_all_by_label("Import…").next().unwrap().click();
        h.run();
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(file)));
        h.run();
        let app = h.state();
        let shop = app.wb.ws.collections().join("Shop");
        assert_eq!(app.wb.ws.load_requests_in(&shop, None).unwrap().len(), 2);
        let Some(Dialog::Paste { note, .. }) = &app.wb.dialog else {
            panic!("the dialog stays to say what didn't come over");
        };
        assert!(note.contains("signed: asap auth"), "{note}");
        assert_eq!(draft(&h).body, parts);

        // A second import of the same environment never replaces the first, which may
        // hold this machine's secrets by now.
        let env = r#"{ "name": "Prod", "values": [{ "key": "host", "value": "h" }] }"#;
        for _ in 0..2 {
            h.state_mut().wb.dialog = Some(Dialog::Paste {
                text: env.into(),
                note: String::new(),
            });
            // The modal re-centres a frame after its content shrinks; a pointer click
            // must aim where the button ends up.
            h.run_steps(2);
            h.get_by_label("Import").click();
            h.run();
            let note = match &h.state().wb.dialog {
                Some(Dialog::Paste { note, .. }) => Some(note.as_str()),
                _ => None,
            };
            assert_eq!(note, None, "nothing to report closes it");
        }
        assert_eq!(h.state().wb.envs, ["dev", "Prod", "Prod copy"]);

        // Insomnia keeps its environments in the collection's export; they arrive with it,
        // under the same never-replace rule.
        let insomnia = "type: collection.insomnia.rest/5.0\nname: Ins\ncollection: []\n\
                        environments:\n  subEnvironments:\n    - name: Prod\n      data: {a: b}\n";
        h.state_mut().wb.dialog = Some(Dialog::Paste {
            text: insomnia.into(),
            note: String::new(),
        });
        h.run_steps(2);
        h.get_by_label("Import").click();
        h.run();
        assert_eq!(
            h.state().wb.envs,
            ["dev", "Prod", "Prod copy", "Prod copy 2"]
        );
        assert!(
            h.state().wb.status.ends_with("and 1 environment"),
            "{}",
            h.state().wb.status
        );
    }

    /// Postman's Native Git keeps a workspace as folders of YAML; dropping that folder
    /// brings its collections, environments and globals at once.
    #[test]
    fn a_postman_v3_folder_dropped_on_the_dialog_is_imported() {
        let mut h = with_request("postman-v3");
        let dir = h.state().wb.ws.root.with_extension("native-git");
        let files = [
            (
                "postman/collections/Orders/List.request.yaml",
                "$kind: http-request\nmethod: GET\nurl: '{{base}}/orders'\n",
            ),
            (
                "postman/environments/Stage.environment.yaml",
                "name: Stage\nvalues:\n  - key: base\n    value: https://stage.test\n",
            ),
            (
                "postman/globals/workspace.globals.yaml",
                "values:\n  - key: team\n    value: red\n",
            ),
        ];
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        // The toolbar's, drawn before the empty tree's.
        h.get_all_by_label("Import…").next().unwrap().click();
        h.run();
        assert!(h.query_by_label("Choose folder…").is_some());
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(dir.clone())));
        h.run();
        let app = h.state();
        assert!(app.wb.dialog.is_none(), "everything came over");
        let orders = app.wb.ws.collections().join("Orders");
        assert_eq!(app.wb.ws.load_requests_in(&orders, None).unwrap().len(), 1);
        assert!(
            app.wb.envs.contains(&"Stage".to_owned()),
            "{:?}",
            app.wb.envs
        );
        let (globals, _) = app.wb.ws.load_env(None).unwrap();
        assert!(
            globals
                .iter()
                .any(|kv| kv.key == "team" && kv.value == "red")
        );
        assert_eq!(
            app.wb.status,
            "Imported 1 requests into \"Orders\" and 1 environment and 1 globals"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_opens_a_copy_of_what_is_saved() {
        let mut h = with_request("duplicate");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://unsaved.test".into();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::D);
        h.run();
        let app = h.state();
        let open = app.wb.open.as_ref().unwrap();
        assert_eq!(app.wb.ws.display_name(&open.path), "r copy");
        assert_eq!(open.draft.url, "", "unsaved edits stay with the original");
        assert_eq!(app.wb.tabs.len(), 2);
        assert!(
            app.wb.tabs[0]
                .parked
                .as_ref()
                .is_some_and(|p| p.open.dirty()),
            "the original keeps its edits"
        );
        assert!(app.wb.status.contains("r copy"), "{}", app.wb.status);
    }

    #[test]
    fn code_panel_shows_what_send_sends_and_keeps_the_language() {
        let mut h = with_request("code");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "{{host}}/items".into();
        button(&h, "Code").click();
        h.run();
        let snippet = |h: &Harness<'_, App>| {
            let roles = [Role::MultilineTextInput, Role::TextInput];
            let nodes = roles.into_iter().flat_map(|r| h.get_all_by_role(r));
            nodes
                .filter_map(|n| n.value())
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Variables are filled in, as for Send.
        let code = snippet(&h);
        assert!(
            code.contains("curl --location 'http://127.0.0.1:1/items'"),
            "{code}"
        );
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("cURL");
        h.get(picker).click();
        h.run();
        h.get_by_label("Go (net/http)").click();
        h.run();
        let code = snippet(&h);
        assert!(
            code.contains(r#"http.NewRequest("GET", "http://127.0.0.1:1/items", nil)"#),
            "{code}"
        );
        shot(&mut h, "code-panel");
        // A long line runs on, to be scrolled to, rather than breaking mid-URL at the edge.
        h.state_mut().wb.open.as_mut().unwrap().draft.url =
            "{{host}}/".to_owned() + &"x".repeat(400);
        h.run();
        let widest = (h.get_all_by_role(Role::MultilineTextInput))
            .map(|n| n.rect().width())
            .fold(0.0, f32::max);
        assert!(widest > 1200.0, "wider than the window: {widest}");
        let mut h = harness(h.state().wb.ws.clone());
        h.run();
        assert_eq!(
            h.state().wb.code_lang,
            "Go (net/http)",
            "kept for next time"
        );
    }

    #[test]
    fn sidebar_filter_finds_requests_inside_closed_folders() {
        let ws = workspace("filter");
        let root = ws.collections();
        let users = ws.create_folder(&root, "users").unwrap();
        ws.create_request(&users, "list users").unwrap();
        ws.create_request(&root, "health").unwrap();
        let mut h = harness(ws);
        h.run();
        assert!(
            h.query_by_label("list users").is_none(),
            "folders start closed"
        );
        h.get_all_by_role(Role::TextInput)
            .find(|n| n.accesskit_node().placeholder() == Some(FILTER_HINT))
            .unwrap()
            .click();
        h.run();
        // One key at a time: the × appearing after the first must not take the focus.
        for c in ["L", "I", "S", "T"] {
            h.event(egui::Event::Text(c.into()));
            h.run();
        }
        assert_eq!(h.state().wb.tree_filter, "LIST");
        h.get_by_label("list users");
        assert!(h.query_by_label("health").is_none());
        // Escape clears it, as in a search field.
        h.key_press(Key::Escape);
        h.run();
        assert_eq!(h.state().wb.tree_filter, "");
        h.get_by_label("health");
    }

    #[test]
    fn bulk_edit_takes_pasted_lines_and_keeps_descriptions() {
        let mut h = with_request("bulk");
        h.state_mut().wb.open.as_mut().unwrap().draft.headers = vec![KeyValue {
            description: "who is asking".into(),
            ..KeyValue::new("x-user", "bob")
        }];
        h.run();
        h.get_by_label("Headers (1)").click();
        h.run();
        h.get_by_label("Bulk Edit").click();
        h.run();
        // The only multi-line box on the Headers tab.
        let editor = |h: &Harness<'_, App>| {
            let n = h.query_by_role(Role::MultilineTextInput);
            n.map(|n| n.value().unwrap_or_default())
        };
        assert_eq!(editor(&h).as_deref(), Some("x-user: bob"));
        // Replace it all with what devtools shows, one header switched off.
        h.get_by_role(Role::MultilineTextInput).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.event(egui::Event::Paste("x-user: alice\n//x-debug: 1".into()));
        h.run();
        let user = KeyValue {
            description: "who is asking".into(),
            ..KeyValue::new("x-user", "alice")
        };
        let debug = KeyValue {
            enabled: false,
            ..KeyValue::new("x-debug", "1")
        };
        assert_eq!(draft(&h).headers, [user, debug]);
        h.get_by_label("Key-Value Edit").click();
        h.run();
        assert_eq!(editor(&h), None, "back to the table");
    }

    /// A rename is the name from then on: the tab open on that request holds it too, so
    /// saving the tab, unsaved edits and all, doesn't put the old name back.
    #[test]
    fn a_renamed_request_keeps_its_name_when_its_tab_is_saved() {
        let ws = workspace("rename-save");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let r = ws.create_request(&api, "old").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.activate(r.clone(), true);
        h.run();
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://edited.test".into();
        h.state_mut().wb.dialog = Some(Dialog::name(NameKind::Rename(r.clone()), "old"));
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.event(egui::Event::Text("new".into()));
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none(), "renamed");
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        let saved = h.state().wb.ws.load_request(&r).unwrap();
        assert_eq!(
            (saved.name.as_str(), saved.url.as_str()),
            ("new", "http://edited.test")
        );
        assert_eq!(h.state().wb.open.as_ref().unwrap().name(), "new");
    }

    /// A folder's variable may be made of its collection's, and an environment's of a
    /// global: neither is red as if it were nowhere. Variables paste in bulk as headers
    /// do; hidden secrets don't, the text would show them.
    #[test]
    fn scope_variables_see_the_scopes_above_and_edit_in_bulk() {
        let ws = workspace("scope-vars");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let users = ws.create_folder(&api, "users").unwrap();
        for (dir, var) in [
            (&api, KeyValue::new("base", "http://x.test")),
            (&users, KeyValue::new("url", "{{base}}/users")),
        ] {
            let mut f = ws.load_folder(dir).unwrap();
            f.vars = vec![var];
            ws.save_folder(dir, &f).unwrap();
        }
        ws.save_env(None, &[KeyValue::new("g", "1")], &[]).unwrap();
        let secret = [KeyValue::new("s", "hidden")];
        ws.save_env(Some("dev"), &[KeyValue::new("e", "{{g}}+1")], &secret)
            .unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.open_folder_editor(users);
        h.run();
        assert_eq!(painted_color(&h, "{{base}}/users"), Some(varedit::DEFINED));
        h.get_by_label("Bulk Edit").click();
        h.run();
        h.get_by_role(Role::MultilineTextInput).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.event(egui::Event::Paste("url: {{base}}/v2\n//debug: 1".into()));
        h.run();
        let debug = KeyValue {
            enabled: false,
            ..KeyValue::new("debug", "1")
        };
        let vars = &h.state().wb.folder_editor().unwrap().folder.vars;
        assert_eq!(*vars, [KeyValue::new("url", "{{base}}/v2"), debug]);

        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        h.run();
        assert_eq!(painted_color(&h, "{{g}}+1"), Some(varedit::DEFINED));
        // The folder page's says Key-Value Edit now; the secrets are hidden.
        assert_eq!(h.get_all_by_label("Bulk Edit").count(), 1, "shared only");
    }

    /// Each folder or collection page is a tab of its own: opening another keeps the
    /// first, unsaved edits included; its chip brings it back; opening it again doesn't
    /// add a second; closing the one in front shows its neighbour.
    #[test]
    fn folder_pages_open_side_by_side() {
        let ws = workspace("folder-tabs");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let users = ws.create_folder(&api, "users").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.open_folder_editor(api.clone());
        (h.state_mut().wb.folders[0].folder.vars).push(KeyValue::new("edited", "1"));
        h.state_mut().wb.open_folder_editor(users.clone());
        h.run();
        let dirs = |h: &Harness<'_, App>| {
            let folders = h.state().wb.folders.iter();
            folders.map(|f| f.dir.clone()).collect::<Vec<_>>()
        };
        assert_eq!(dirs(&h), [api.clone(), users.clone()]);
        assert_eq!(h.state().wb.folder_editor().unwrap().dir, users);
        h.get_by_label("Collection: api").click();
        h.run();
        let ed = h.state().wb.folder_editor().unwrap();
        assert!(ed.dir == api && ed.folder != ed.saved, "its edits kept");
        h.state_mut().wb.open_folder_editor(users.clone());
        h.run();
        assert_eq!(dirs(&h).len(), 2, "one tab per folder");
        h.get_all_by_label("Close the folder settings")
            .nth(1)
            .unwrap()
            .click();
        h.run();
        assert_eq!(dirs(&h), std::slice::from_ref(&api));
        assert!(h.state().wb.folder_shown);
        assert_eq!(h.state().wb.folder_editor().unwrap().dir, api);
    }

    /// A folder page stays open beside the tree: saving it writes what it edits and
    /// leaves the tree's sort and order as the tree last set them. A page asked about
    /// and then saved asks again about later edits, on its X and on quitting.
    #[test]
    fn a_folder_page_saves_its_own_parts_and_asks_before_dropping_edits() {
        let ws = workspace("folder-save-parts");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.open_folder_editor(api.clone());
        h.run();
        // Sort requests, from the tree's menu, while the page is open.
        let mut sorted = h.state().wb.ws.load_folder(&api).unwrap();
        (sorted.sort, sorted.descending) = (model::SortBy::Name, true);
        h.state().wb.ws.save_folder(&api, &sorted).unwrap();
        let edit = |h: &mut Harness<'_, App>, key: &str| {
            let app = h.state_mut();
            (app.wb.folders[0].folder.vars).push(KeyValue::new(key, "1"));
            h.run();
        };
        edit(&mut h, "a");
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        let saved = h.state().wb.ws.load_folder(&api).unwrap();
        assert_eq!(saved.vars, [KeyValue::new("a", "1")]);
        assert_eq!((saved.sort, saved.descending), (model::SortBy::Name, true));

        edit(&mut h, "b");
        h.get_by_label("Close the folder settings").click();
        h.run();
        assert!(h.state().wb.folders[0].confirm_discard, "asked");
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        edit(&mut h, "c");
        h.get_by_label("Close the folder settings").click();
        h.run();
        assert_eq!(h.state().wb.folders.len(), 1, "asked again, not closed");

        // Quitting asks the same, with the page brought to the front.
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        edit(&mut h, "d");
        h.state_mut().wb.folder_shown = false;
        let views = &mut h.input_mut().viewports;
        let root_view = views.entry(egui::ViewportId::ROOT).or_default();
        root_view.events.push(egui::ViewportEvent::Close);
        h.run();
        assert!(h.state().wb.folder_shown && h.state().wb.folders[0].confirm_discard);
    }

    /// While a folder page is in front, the keys act on it, not on the request hidden
    /// behind: ⌘W closes the page, F2 renames the folder, ⌘Enter sends nothing, and ⌘1
    /// goes to the first request tab.
    #[test]
    fn keys_act_on_the_folder_page_in_front() {
        let ws = workspace("folder-keys");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let r = ws.create_request(&api, "r").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.activate(r.clone(), true);
        h.state_mut().wb.open_folder_editor(api.clone());
        h.run();
        h.key_press(Key::F2);
        h.run();
        let renaming = match &h.state().wb.dialog {
            Some(Dialog::Name {
                kind: NameKind::Rename(p),
                ..
            }) => p.clone(),
            _ => panic!("no Rename dialog"),
        };
        assert_eq!(renaming, api);
        h.state_mut().wb.dialog = None;
        h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
        h.run();
        assert!(h.state().wb.pending.is_empty(), "nothing sent");
        h.key_press_modifiers(Modifiers::COMMAND, Key::Num1);
        h.run();
        assert!(!h.state().wb.folder_shown, "at the request's tab");
        h.state_mut().wb.open_folder_editor(api.clone());
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::W);
        h.run();
        assert!(h.state().wb.folders.is_empty(), "the page closed");
        assert_eq!(h.state().wb.tabs.len(), 1, "the request's tab stays");
    }

    /// The environment editor sits over a request: typing into its script goes into the
    /// environment's, not also into the request's behind it, and Escape leaves the
    /// field before it closes the editor.
    #[test]
    fn the_environment_editor_keeps_its_fields_and_escape_to_itself() {
        let mut h = with_request("env-over-request");
        (h.state_mut().wb.req_tab, h.state_mut().wb.script_tab) = (ReqTab::Scripts, ScriptTab::Pre);
        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        // Not the Variables tab's blank row: it isn't drawn on this one.
        h.state_mut().wb.env_editor.as_mut().unwrap().tab = FolderTab::Scripts;
        h.state_mut().focus_request = None;
        h.run();
        let id = egui::Id::new(("env", "pre-request-script"));
        h.ctx.memory_mut(|m| m.request_focus(id));
        h.run();
        h.event(egui::Event::Text("x".into()));
        h.key_press(Key::Enter);
        h.run();
        let ed = h.state().wb.env_editor.as_ref().unwrap();
        assert_eq!(ed.scope.pre_request, "x\n");
        assert_eq!(draft(&h).pre_request, "", "the request's untouched");
        h.key_press(Key::Escape);
        h.run();
        assert!(
            h.state().wb.env_editor.is_some(),
            "Escape left the script only"
        );
        h.key_press(Key::Escape);
        h.run();
        let ed = h.state().wb.env_editor.as_ref().unwrap();
        assert!(ed.confirm_discard, "then asks before dropping the edit");
    }

    #[test]
    fn keyboard_reaches_new_request_and_the_url() {
        let mut h = with_request("keys");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://old.test/x".into();
        h.run();
        // Like a browser's address bar: focused and selected, so typing replaces it.
        h.key_press_modifiers(Modifiers::COMMAND, Key::L);
        h.run();
        h.event(egui::Event::Text("http://new.test".into()));
        h.run();
        assert_eq!(draft(&h).url, "http://new.test");
        h.key_press_modifiers(Modifiers::COMMAND, Key::N);
        h.run();
        assert!(matches!(
            h.state().wb.dialog,
            Some(Dialog::Name {
                kind: NameKind::NewRequest(_),
                ..
            })
        ));
    }

    #[test]
    fn history_brings_back_what_was_sent() {
        let mut h = with_request("history");
        let sent = crate::http::tests::echo_server();
        type_into(&mut h, 0, &sent);
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        let entry = &h.state().wb.history[0];
        assert_eq!((entry.display().as_str(), entry.status), ("r", 200));
        let r = h.state().wb.open.as_ref().unwrap().path.clone();
        assert_eq!(
            entry.path,
            h.state().wb.ws.key(&r),
            "kept by id, not by its name"
        );
        assert_eq!(
            h.state().wb.ws.load_history(),
            h.state().wb.history,
            "persisted"
        );

        // Edit after sending, then go back to what was sent.
        type_into(&mut h, 0, "/later");
        h.get_by_label("History").click();
        h.run();
        // The sidebar row comes before the request heading of the same name.
        h.get_all_by_label("r").next().unwrap().click();
        h.run();
        h.get_by_label("Discard").click(); // the unsaved "/later" edit
        h.run();
        assert_eq!(draft(&h).url, sent);

        // Clearing every sent request can't be undone: it asks first, and Cancel keeps them.
        h.get_by_label("Clear").click();
        h.run();
        assert!(matches!(
            h.state().wb.dialog,
            Some(Dialog::Confirm(Doomed::History))
        ));
        assert!(h.query_by_label_contains("Delete all 1 requests").is_some());
        h.get_by_label("Cancel").click();
        h.run();
        assert_eq!(h.state().wb.history.len(), 1, "Cancel clears nothing");
        h.get_by_label("Clear").click();
        h.run();
        button(&h, "Clear history").click();
        h.run();
        assert!(h.state().wb.dialog.is_none());
        assert!(h.state().wb.history.is_empty() && h.state().wb.ws.load_history().is_empty());
        assert!(
            h.query_by_label("Click to load what was sent.").is_none(),
            "no rows to click"
        );
    }

    /// Sends of one request were identical rows: each says when, and a filter finds one
    /// by its name or its URL among the last 200.
    #[test]
    fn history_rows_say_when_and_filter_by_name_or_url() {
        let mut h = with_request("history-filter");
        let entry = |path: &str, url: &str, secs_ago: u64| {
            let request = Request {
                url: url.into(),
                ..Default::default()
            };
            let mut e = HistoryEntry::new(path.into(), 200, 5, request);
            e.at -= secs_ago;
            e
        };
        h.state_mut().wb.history = vec![
            entry("users/list", "http://a/u", 7200),
            entry("orders/get", "http://b/orders/1", 0),
        ];
        h.state_mut().wb.show_history = true;
        h.run();
        assert!(h.query_by_label("2 h ago").is_some() && h.query_by_label("just now").is_some());
        for step in 0..2 {
            let field = (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == Some("Filter by name or URL"))
                .unwrap();
            match step {
                0 => field.click(),
                _ => field.type_text("B/ORDERS"),
            }
            h.run();
        }
        let rows = |h: &Harness<'_, App>| {
            ["users/list", "orders/get"].map(|l| h.query_by_label(l).is_some())
        };
        assert_eq!(rows(&h), [false, true], "by URL, in any case");
        h.state_mut().wb.history_filter = "list".into();
        h.run();
        assert_eq!(rows(&h), [true, false], "by name");
        h.state_mut().wb.history_filter = "nope".into();
        h.run();
        assert!(h.query_by_label("Nothing matches.").is_some());
    }

    /// Resending to watch a header is common: the tab being read stays. One the next
    /// response lacks falls back to the body with the body's tools, not to a blank strip.
    #[test]
    fn the_response_tab_is_kept_across_sends_and_falls_back_whole() {
        let long = "k".repeat(400);
        let head = format!("200 OK\r\nset-cookie: a=1\r\nx-token: {long}");
        let addr = crate::http::tests::serve(move |_| (head.clone(), "{}".into()));
        let mut h = with_request("resp-tab");
        // The empty pane teaches the everyday keys and where the rest are, not all 26.
        assert!(h.query_by_label("Keyboard shortcuts").is_some());
        assert!(h.query_by_label("Next tab").is_none());
        let send = |h: &mut Harness<'_, App>| {
            h.state_mut().wb.response = None;
            h.get_by_label("Send").click();
            wait(h, |app| app.wb.response.is_some());
        };
        h.state_mut().wb.open.as_mut().unwrap().draft.url = format!("http://{addr}/");
        send(&mut h);
        h.get_by_label_contains("Headers (").click();
        h.run();
        // Wrapped inside the pane: there is no sideways scroll to reach the rest.
        let right = h.get_by_label(&long).rect().right();
        assert!(right <= 1200.0, "the header value runs off to {right}");
        send(&mut h);
        assert!(
            h.state().wb.resp_tab == RespTab::Headers,
            "still reading the headers"
        );

        h.get_by_label("Cookies (1)").click();
        h.run();
        show_response(&mut h, "application/json", "{}".into());
        assert!(h.state().wb.resp_tab == RespTab::Body);
        // The response's Body comes after the request's.
        let body = h.get_all_by_label("Body").last().unwrap();
        let lit = body.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True);
        assert!(lit, "the tab shown is the one lit");
        button(&h, "Find");
    }

    /// Resending is mostly to watch one part of the body change: the JSON filter and the
    /// find query that pick it out stay on the new response.
    #[test]
    fn a_resend_keeps_the_filter_and_the_find() {
        let body = r#"{"items":[{"id":1},{"id":2}]}"#;
        let addr = crate::http::tests::serve(move |_| {
            (
                "200 OK\r\ncontent-type: application/json".into(),
                body.into(),
            )
        });
        let mut h = with_request("resend-filter");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = format!("http://{addr}/");
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        fn view<'a>(h: &'a mut Harness<'_, App>) -> &'a mut ResponseView {
            h.state_mut()
                .wb
                .response
                .as_mut()
                .unwrap()
                .result
                .as_mut()
                .unwrap()
        }
        let v = view(&mut h);
        v.filter = "$.items[*].id".into();
        v.apply_filter();
        (v.find.open, v.find.query) = (true, "2".into());
        h.run();
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.history.len() == 2);
        let v = view(&mut h);
        assert_eq!((v.text.as_str(), v.raw()), ("[\n  1,\n  2\n]", body));
        assert_eq!((v.find.open, v.find.query.as_str()), (true, "2"));
    }

    /// A failure says why in the bar, as Postman's does: the chain's last cause is the
    /// one to act on. And the load test has its own way back to the response.
    #[test]
    fn a_failure_says_why_and_the_load_test_closes_from_its_bar() {
        let mut h = with_request("fail-why");
        let chain = "error sending request for url (http://127.0.0.1:1/)\n  caused by: \
                     client error (Connect)\n  caused by: Connection refused (os error 61)";
        h.state_mut().wb.response = Some(Shown {
            result: Err(chain.into()),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        let bar = "Request failed: Connection refused (os error 61)";
        assert!(h.query_by_label(bar).is_some());

        button(&h, "Load test").click();
        h.run();
        assert!(h.state().wb.load.is_some());
        h.get_by_label("Close").click();
        h.run();
        assert!(h.state().wb.load.is_none(), "back to the response");
    }

    /// A send's failure is in the status bar too, red: the response pane shows only the
    /// open tab's. The next Send clears it. A script's failure says nothing was sent, and
    /// why, where the bar read "Request failed: not a function".
    #[test]
    fn a_send_failure_is_in_the_status_bar_until_the_next_send() {
        let addr = crate::http::tests::serve(|_| ("200 OK".into(), "ok".into()));
        let mut h = with_request("send-fail-status");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        (d.url, d.pre_request) = (format!("http://{addr}/"), "\n\npm.nope();".into());
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        let why =
            "Pre-request script failed, request not sent: TypeError: not a function (line 3:4)";
        assert!(h.query_by_label(why).is_some());
        let status = format!("r: {why}");
        assert_eq!(painted_color(&h, &status), Some(RED));

        h.state_mut()
            .wb
            .open
            .as_mut()
            .unwrap()
            .draft
            .pre_request
            .clear();
        h.get_by_label("Send").click();
        wait(&mut h, |app| {
            app.wb.response.as_ref().is_some_and(|s| s.result.is_ok())
        });
        assert!(h.query_by_label(&status).is_none());
    }

    /// A stray click on another body type and back loses nothing, as in Postman: None
    /// emptied a JSON body for good, and leaving Form dropped its rows.
    #[test]
    fn switching_the_body_type_and_back_keeps_what_was_there() {
        let mut h = with_request("body-stash");
        let json = Body::Json {
            text: r#"{"a": 1}"#.into(),
        };
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        (d.method, d.body) = ("POST".into(), json.clone());
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        let pick = |h: &mut Harness<'_, App>, label: &str| {
            h.get_by_label(label).click();
            h.run();
        };
        pick(&mut h, "None");
        assert_eq!(draft(&h).body, Body::None);
        pick(&mut h, "JSON");
        assert_eq!(draft(&h).body, json);
        let form = Body::Form {
            fields: vec![KeyValue::new("q", "1")],
        };
        h.state_mut().wb.open.as_mut().unwrap().draft.body = form.clone();
        pick(&mut h, "Multipart");
        pick(&mut h, "Form");
        assert_eq!(draft(&h).body, form);
        // JSON <-> Text still carries the text across: that's a content-type fix.
        pick(&mut h, "JSON");
        if let Body::Json { text } = &mut h.state_mut().wb.open.as_mut().unwrap().draft.body {
            *text = "plain".into();
        }
        pick(&mut h, "Text");
        assert_eq!(
            draft(&h).body,
            Body::Text {
                text: "plain".into()
            }
        );
    }

    /// Each kind of request shows the tabs it uses and no others: a WebSocket's Body went
    /// out on its handshake, gRPC's Params broke the call's path, and streams had Scripts
    /// that never run. A body from another kind doesn't come along either.
    #[test]
    fn each_kind_shows_the_tabs_it_uses_and_drops_what_it_cannot_send() {
        let mut h = with_request("kind-tabs");
        let set = |h: &mut Harness<'_, App>, method: &str| {
            h.state_mut().wb.open.as_mut().unwrap().draft.method = method.into();
            h.run();
        };
        let shows = |h: &Harness<'_, App>, label: &str| h.query_by_label(label).is_some();
        h.state_mut().wb.req_tab = ReqTab::Scripts;
        set(&mut h, "WS");
        assert!(!shows(&h, "Body") && !shows(&h, "Scripts") && !shows(&h, "Asserts"));
        assert!(
            h.state().wb.req_tab == ReqTab::Params,
            "off a tab it doesn't have"
        );
        set(&mut h, "MQTT");
        assert!(shows(&h, "Topics") && !shows(&h, "Scripts") && !shows(&h, "Params"));
        set(&mut h, "SOCKETIO");
        assert!(shows(&h, "Auth payload") && !shows(&h, "Vars"));
        set(&mut h, "GRPC");
        assert!(shows(&h, "Message") && shows(&h, "Metadata") && shows(&h, "Scripts"));
        assert!(!shows(&h, "Params"));
        // Nothing to call yet: Send waits for a method rather than failing on "".
        assert!(button(&h, "Send").accesskit_node().is_disabled());
        h.state_mut().wb.open.as_mut().unwrap().draft.rpc = "pkg.Svc/Get".into();
        h.run();
        assert!(!button(&h, "Send").accesskit_node().is_disabled());
        set(&mut h, "GRAPHQL");
        // The tab, not the editor's own "Query" label below it.
        let left = |h: &Harness<'_, App>, label: &str| {
            h.get_all_by_label(label).next().unwrap().rect().left()
        };
        assert!(
            left(&h, "Query") < left(&h, "Params"),
            "the query comes first"
        );
        // Its query as JSON would go out as a handshake body or a gRPC message.
        set(&mut h, "WS");
        assert_eq!(draft(&h).body, Body::None);

        // MQTT signs in with Basic only; Digest and NTLM need an HTTP challenge.
        let offered = |h: &mut Harness<'_, App>, method: &str| {
            set(h, method);
            h.state_mut().wb.req_tab = ReqTab::Auth;
            h.run();
            let combo = egui_kittest::kittest::By::new().role(Role::ComboBox);
            h.get(combo.value("Inherit from parent")).click();
            h.run();
            let all = ["Basic auth", "Bearer token", "Digest auth", "NTLM"];
            let got: Vec<_> = all
                .into_iter()
                .filter(|l| h.query_by_label(l).is_some())
                .collect();
            h.key_press(Key::Escape);
            h.run();
            got
        };
        assert_eq!(offered(&mut h, "MQTT"), ["Basic auth"]);
        assert_eq!(offered(&mut h, "WS"), ["Basic auth", "Bearer token"]);
        assert_eq!(offered(&mut h, "GET").len(), 4);
    }

    /// MQTT 5 properties can't be set on 3.1.1 (they failed only on Publish), and the tab
    /// says how to get them. Reset on MQTT keeps the topics.
    #[test]
    fn mqtt_properties_wait_for_5_and_reset_keeps_the_topics() {
        let mut h = with_request("mqtt-props");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "MQTT".into();
        d.mqtt.topics = vec![model::Topic {
            filter: "a/#".into(),
            ..Default::default()
        }];
        h.state_mut().wb.req_tab = ReqTab::Properties;
        h.run();
        fn field<'h>(h: &'h Harness<'_, App>) -> egui_kittest::Node<'h> {
            let mut all = h.get_all_by_role(Role::TextInput);
            all.find(|n| n.accesskit_node().placeholder() == Some("application/json"))
                .unwrap()
        }
        assert!(field(&h).accesskit_node().is_disabled());
        h.get_by_label("Use MQTT 5.0").click();
        h.run();
        assert!(draft(&h).mqtt.v5 && !field(&h).accesskit_node().is_disabled());
        // As wide as asked: the grid once squeezed it to 40 px.
        assert!(field(&h).rect().width() >= 240.0, "{:?}", field(&h).rect());

        h.state_mut().wb.req_tab = ReqTab::Settings;
        h.run();
        // Hints wrap: the Last will row's QoS and Retain pushed them past the edge.
        let hint = "Off: the broker keeps subscriptions and queued messages for this client ID";
        let right = h.get_by_label(hint).rect().right();
        assert!(right <= 1200.0, "cut off at {right}");
        // Below the fold of a long tab: by accessibility rather than a pointer.
        h.get_by_label("Reset to defaults").click_accesskit();
        h.run();
        let m = &draft(&h).mqtt;
        assert!(!m.v5 && m.topics.len() == 1, "{m:?}");
        assert!(
            button(&h, "Reset to defaults")
                .accesskit_node()
                .is_disabled()
        );
    }

    /// Each kind of dialog keeps its own size: the shortcut list once opened as short as
    /// the Import box before it, cut mid-row.
    #[test]
    fn a_dialog_opens_at_its_own_size_whatever_came_before() {
        let mut h = with_request("dialog-size");
        h.state_mut().act(Action::ImportAny);
        h.run();
        h.get_by_label("Close").click();
        h.run();
        h.state_mut().act(Action::Shortcuts);
        h.run();
        h.run();
        let last = h.get_by_label("Default text size").rect();
        let close = h.get_by_label("Close").rect();
        assert!(
            last.bottom() <= close.top(),
            "cut off: {last:?} above {close:?}"
        );
    }

    #[test]
    fn cookies_from_a_login_are_sent_back_and_can_be_deleted() {
        let addr = crate::http::tests::serve(|req| match req.starts_with("GET /login ") {
            true => ("200 OK\r\nset-cookie: sid=abc; Path=/".into(), "ok".into()),
            false => ("200 OK\r\ncontent-type: text/plain".into(), req.to_owned()),
        });
        let mut h = with_request("cookies");
        let send = |h: &mut Harness<'_, App>, path: &str| {
            h.state_mut().wb.open.as_mut().unwrap().draft.url = format!("http://{addr}{path}");
            h.state_mut().wb.response = None;
            h.get_by_label("Send").click();
            wait(h, |app| app.wb.response.is_some());
        };
        send(&mut h, "/login");
        send(&mut h, "/me");
        let shown = h
            .state()
            .wb
            .response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert!(
            shown.text.contains("\r\ncookie: sid=abc\r\n"),
            "{}",
            shown.text
        );
        // Survives a restart.
        let saved = h.state().wb.ws.load_cookies();
        assert!(saved.contains("sid"), "{saved}");

        h.get_by_label("Cookies").click();
        h.run();
        h.get_by_label("sid=abc");
        h.get_by_label("Delete").click();
        h.run();
        assert!(h.state().wb.cookies.rows().is_empty());
        assert!(!h.state().wb.ws.load_cookies().contains("sid"));

        // A dialog like the others: Esc closes it.
        h.key_press(Key::Escape);
        h.run();
        assert!(!h.state().wb.cookie_manager);
        send(&mut h, "/login");
        h.get_by_label("Cookies").click();
        h.run();
        // Every login at once, with no undo: asked first, over the jar, and Cancel keeps it.
        h.get_by_label("Clear all").click();
        h.run();
        assert!(h.query_by_label_contains("Delete all 1 cookies").is_some());
        h.get_by_label("Cancel").click();
        h.run();
        assert_eq!(h.state().wb.cookies.rows().len(), 1);
        assert!(h.state().wb.cookie_manager, "the jar stays open");
        h.get_by_label("Clear all").click();
        h.run();
        button(&h, "Delete all cookies").click();
        h.run();
        assert!(h.state().wb.cookies.rows().is_empty());
        assert!(h.state().wb.dialog.is_none() && h.state().wb.cookie_manager);
        h.get_by_label("Close").click();
        h.run();
        assert!(!h.state().wb.cookie_manager);
    }

    /// As if the open request had just been sent and answered 200 with this body.
    fn show_response(h: &mut Harness<'_, App>, content_type: &str, body: String) {
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), content_type.into())],
                body,
                truncated: false,
                sent: Default::default(),
                bytes: None,
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
    }

    #[test]
    fn dragging_in_the_tree_moves_requests_and_their_tabs_follow() {
        let ws = workspace("drag");
        let top = ws.collections();
        let api = ws.create_folder(&top, "api").unwrap();
        let path = ws.create_request(&top, "r").unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.activate(path.clone(), true);
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://unsaved".into();
        h.run();
        let drag = |h: &mut Harness<'_, App>, from: egui::Pos2, to: egui::Pos2| {
            h.drag_at(from);
            h.run();
            // Past egui's drag threshold, then over the target.
            h.hover_at(from + egui::vec2(0.0, 12.0));
            h.run();
            h.hover_at(to);
            h.run();
            shot(h, "47-tree-drag");
            h.drop_at(to);
            h.run();
        };
        let r = h.get_all_by_label("r").next().unwrap().rect().center();
        let folder = h.get_by_label("api").rect().center();
        drag(&mut h, r, folder);
        // Moved, it keeps its id: the file's name is the same in the new folder.
        let moved = api.join(path.file_name().unwrap());
        assert!(
            h.state().wb.ws.load_request(&moved).is_ok(),
            "{}",
            h.state().wb.status
        );
        // The tab follows the file, unsaved edits and all.
        assert_eq!(h.state().wb.tabs[0].path, moved);
        assert_eq!(draft(&h).url, "http://unsaved");
        // And back out: the space under the tree is the top level.
        let r = h.get_all_by_label("r").next().unwrap().rect().center();
        drag(&mut h, r, egui::pos2(r.x, 600.0));
        assert!(h.state().wb.ws.load_request(&path).is_ok());
        assert_eq!(h.state().wb.open.as_ref().unwrap().path, path);
    }

    #[test]
    fn dragging_onto_a_row_edge_arranges_the_tree() {
        let ws = workspace("arrange");
        let top = ws.collections();
        ws.create_folder(&top, "api").unwrap();
        ws.create_request(&top, "a").unwrap();
        ws.create_request(&top, "b").unwrap();
        let mut h = harness(ws);
        h.run();
        let drag = |h: &mut Harness<'_, App>, from: egui::Pos2, to: egui::Pos2| {
            h.drag_at(from);
            h.run();
            h.hover_at(from + egui::vec2(0.0, 12.0));
            h.run();
            h.hover_at(to);
            h.run();
            h.drop_at(to);
            h.run();
        };
        let order = |h: &Harness<'_, App>| -> Vec<String> {
            (h.state().wb.ws.tree().iter())
                .map(|n| h.state().wb.name_of(n.path()))
                .collect()
        };
        let row =
            |h: &Harness<'_, App>, name: &str| h.get_all_by_label(name).next().unwrap().rect();
        // b onto a's upper half: before a.
        let (b, a) = (row(&h, "b"), row(&h, "a"));
        drag(&mut h, b.center(), egui::pos2(a.center().x, a.top() + 2.0));
        assert_eq!(order(&h), ["api", "b", "a"], "{}", h.state().wb.status);
        // a onto the folder header's top edge: before the folder, not into it.
        let (a, folder) = (row(&h, "a"), h.get_by_label("api").rect());
        drag(
            &mut h,
            a.center(),
            egui::pos2(folder.center().x, folder.top() + 1.0),
        );
        assert_eq!(order(&h), ["a", "api", "b"]);
        let a = h.state().wb.ws.request_path("a").unwrap();
        assert!(a.starts_with(&top) && h.state().wb.ws.exists(&a));
    }

    /// Every height over the tree lands somewhere: the spacing between rows belongs to the
    /// rows beside it (a drop there did nothing), a folder takes what's dropped on its
    /// middle, and below the last row is the top level.
    #[test]
    fn every_height_over_the_tree_has_a_drop_target() {
        let root = Path::new("/c");
        let row = |name: &str, top: f32, folder| TreeRow {
            path: root.join(name),
            rect: egui::Rect::from_min_size(egui::pos2(0.0, top), egui::vec2(100.0, 20.0)),
            folder,
        };
        let rows = [
            row("a.toml", 0.0, None),
            row("f", 24.0, Some(false)),
            row("b.toml", 48.0, None),
        ];
        let at = |y| drop_at(&rows, y, 4.0, root);
        let beside = |name: &str, after| Some(DropAt::Beside(root.join(name), after));
        assert_eq!(at(-3.0), None, "above the tree");
        assert_eq!(at(5.0), beside("a.toml", false));
        assert_eq!(at(15.0), beside("a.toml", true));
        assert_eq!(at(21.5), beside("a.toml", true), "the gap under a");
        assert_eq!(at(23.0), beside("f", false), "the gap over f");
        assert_eq!(at(34.0), Some(DropAt::Into(root.join("f"))));
        assert_eq!(at(43.0), beside("f", true), "the bottom of a closed folder");
        assert_eq!(at(200.0), Some(DropAt::Into(root.to_owned())));
    }

    /// Ctrl+click and Shift+click pick several requests; dragging one of them takes them
    /// all, in the tree's order, and the picked ones are deleted together.
    #[test]
    fn picked_requests_move_and_delete_together() {
        let ws = workspace("pick");
        let top = ws.collections();
        let api = ws.create_folder(&top, "api").unwrap();
        for name in ["a", "b", "c", "d"] {
            ws.create_request(&top, name).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        let row =
            |h: &Harness<'_, App>, name: &str| h.get_all_by_label(name).next().unwrap().rect();
        let click = |h: &mut Harness<'_, App>, name: &str, m: Modifiers| {
            h.get_all_by_label(name).next().unwrap().click_modifiers(m);
            h.run();
        };
        let names = |h: &Harness<'_, App>| -> Vec<String> {
            (h.state().wb.tree_picked.iter())
                .map(|p| h.state().wb.name_of(p))
                .collect()
        };
        click(&mut h, "a", Modifiers::NONE);
        // The open request is the first one picked.
        click(&mut h, "c", Modifiers::COMMAND);
        assert_eq!(names(&h), ["a", "c"]);
        // From the last picked to here, requests only.
        click(&mut h, "d", Modifiers::SHIFT);
        assert_eq!(names(&h), ["d", "c"]);
        click(&mut h, "b", Modifiers::COMMAND);
        click(&mut h, "d", Modifiers::COMMAND);
        assert_eq!(names(&h), ["c", "b"]);
        shot(&mut h, "51-tree-picked");
        let (from, to) = (row(&h, "c").center(), row(&h, "api").center());
        h.drag_at(from);
        h.run();
        h.hover_at(from + egui::vec2(0.0, 12.0));
        h.run();
        h.hover_at(to);
        h.run();
        shot(&mut h, "52-tree-drag-picked");
        h.drop_at(to);
        h.run();
        let order = |h: &Harness<'_, App>, dir: &Path| -> Vec<String> {
            let tree = h.state().wb.ws.tree();
            let nodes = match dir == top {
                true => &tree[..],
                false => apitool_core::docs::find(&tree, dir).unwrap(),
            };
            nodes
                .iter()
                .map(|n| h.state().wb.name_of(n.path()))
                .collect()
        };
        assert_eq!(order(&h, &api), ["b", "c"], "{}", h.state().wb.status);
        assert_eq!(order(&h, &top), ["api", "a", "d"]);
        assert!(h.state().wb.tree_picked.is_empty());
        // Both again, then their menu deletes the two.
        click(&mut h, "b", Modifiers::NONE);
        click(&mut h, "c", Modifiers::COMMAND);
        h.get_all_by_label("c").next().unwrap().click_secondary();
        h.run();
        button(&h, "Delete 2 items").click();
        h.run();
        shot(&mut h, "53-tree-delete-picked");
        // The heading, then the button.
        h.get_all_by_label("Delete").last().unwrap().click();
        h.run();
        assert!(order(&h, &api).is_empty(), "{}", h.state().wb.status);
        assert_eq!(order(&h, &top), ["api", "a", "d"]);
        // Their tabs went with them.
        assert!(
            h.state()
                .wb
                .tabs
                .iter()
                .all(|t| t.path.starts_with(&top) && !t.path.starts_with(&api))
        );
    }

    /// Delete, or ⌘⌫ on a Mac keyboard, asks to delete the picked rows as their menu does;
    /// in a text field the key stays with the text.
    #[test]
    fn the_delete_key_deletes_the_picked_rows_but_not_while_typing() {
        let ws = workspace("delete-key");
        let top = ws.collections();
        let paths: Vec<PathBuf> = (["a", "b", "c"].iter())
            .map(|n| ws.create_request(&top, n).unwrap())
            .collect();
        let mut h = harness(ws);
        h.run();
        let click = |h: &mut Harness<'_, App>, name: &str, m: Modifiers| {
            h.get_all_by_label(name).next().unwrap().click_modifiers(m);
            h.run();
        };
        click(&mut h, "a", Modifiers::NONE);
        click(&mut h, "b", Modifiers::COMMAND);
        h.key_press_modifiers(Modifiers::COMMAND, Key::L);
        h.run();
        h.key_press(Key::Delete);
        h.run();
        assert!(
            h.state().wb.dialog.is_none(),
            "typing in the URL, not deleting"
        );
        h.key_press(Key::Escape);
        h.run();
        h.key_press(Key::Delete);
        h.run();
        assert!(matches!(&h.state().wb.dialog, Some(Dialog::Delete(p)) if p.len() == 2));
        h.get_all_by_label("Delete").last().unwrap().click();
        h.run();
        let ws = &h.state().wb.ws;
        assert!(!ws.exists(&paths[0]) && !ws.exists(&paths[1]) && ws.exists(&paths[2]));
        click(&mut h, "c", Modifiers::COMMAND);
        h.key_press_modifiers(Modifiers::COMMAND, Key::Backspace);
        h.run();
        assert!(matches!(&h.state().wb.dialog, Some(Dialog::Delete(p)) if p == &paths[2..]));
    }

    /// A message built on a runtime thread, which reads English, still comes in the user's
    /// language: its template is translated before the task starts.
    #[test]
    fn a_message_from_a_background_task_follows_the_language() {
        let mut h = harness(workspace("zh-network"));
        h.state_mut().wb.appearance.language = crate::i18n::Lang::ZhTw;
        h.run();
        let network = Network {
            proxy: ProxyMode::Manual,
            proxy_url: "not a proxy".into(),
            ..Default::default()
        };
        let ctx = h.ctx.clone();
        h.state_mut().wb.apply_network(network, &repaint(&ctx));
        wait(&mut h, |app| !app.wb.status.is_empty());
        let status = &h.state().wb.status;
        assert!(status.starts_with("網路設定："), "{status}");
    }

    /// The bottom request of a long tree reaches a folder at the top: held near the tree's
    /// top edge, the tree scrolls up until the folder is in view.
    #[test]
    fn a_drag_held_near_the_edge_scrolls_to_a_far_folder() {
        let ws = workspace("far");
        let top = ws.collections();
        let api = ws.create_folder(&top, "api").unwrap();
        for i in 0..60 {
            ws.create_request(&top, &format!("r{i:02}")).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        let rect = |h: &Harness<'_, App>, name: &str| h.get_by_label(name).rect();
        let filter = h.get_by_role(Role::TextInput).rect();
        let tree_top = filter.bottom();
        h.hover_at(rect(&h, "r00").center());
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -5000.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        });
        // Scrolling is animated.
        for _ in 0..60 {
            h.step();
        }
        let from = rect(&h, "r59").center();
        assert!(
            rect(&h, "api").bottom() < tree_top,
            "the folder starts out of view"
        );
        h.drag_at(from);
        h.run();
        h.hover_at(from + egui::vec2(0.0, -12.0));
        h.run();
        let edge = egui::pos2(from.x, tree_top + 12.0);
        for _ in 0..400 {
            if rect(&h, "api").top() >= tree_top {
                break;
            }
            h.hover_at(edge);
            h.step();
        }
        let folder = rect(&h, "api");
        assert!(
            folder.top() >= tree_top,
            "never scrolled to the folder: {folder:?}"
        );
        h.hover_at(folder.center());
        h.step();
        h.drop_at(folder.center());
        h.run();
        assert!(
            h.state().wb.ws.exists(&api.join("r59.toml")),
            "{}",
            h.state().wb.status
        );
    }

    #[test]
    fn a_hovered_tree_row_offers_its_menu_without_a_right_click() {
        let ws = workspace("more");
        let top = ws.collections();
        ws.create_request(&top, "r").unwrap();
        let mut h = harness(ws);
        h.run();
        let row = h.get_all_by_label("r").next().unwrap().rect();
        // The collection header has its own ⋯; the row's is the one on the row's line.
        let on_row = |h: &Harness<'_, App>| {
            h.get_all_by_label("More")
                .filter(|n| n.rect().center().y.round() == row.center().y.round())
                .count()
        };
        assert_eq!(on_row(&h), 0, "only shown while hovered");
        h.hover_at(row.center());
        h.run();
        let more = h
            .get_all_by_label("More")
            .find(|n| n.rect().center().y.round() == row.center().y.round())
            .unwrap()
            .rect()
            .center();
        // Reaching for the button must not hide it.
        h.hover_at(more);
        h.run();
        assert_eq!(on_row(&h), 1);
        h.get_all_by_label("More")
            .find(|n| n.rect().center() == more)
            .unwrap()
            .click();
        h.run();
        shot(&mut h, "49-tree-more");
        button(&h, "Rename").click();
        h.run();
        assert!(matches!(
            &h.state().wb.dialog,
            Some(Dialog::Name { kind: NameKind::Rename(p), .. })
                if *p == h.state().wb.ws.request_path("r").unwrap() && p.starts_with(&top)
        ));
    }

    /// A row's menu starts with what the row is mostly for: a folder's with Run, a
    /// request's with Open in new tab, which keeps the tab shown beside the new one, even
    /// a preview the next click would have reused.
    #[test]
    fn a_row_menu_starts_with_what_the_row_is_for() {
        let ws = workspace("row-menus");
        let top = ws.collections();
        ws.create_folder(&top, "api").unwrap();
        let a = ws.create_request(&top, "a").unwrap();
        let b = ws.create_request(&top, "b").unwrap();
        let mut h = harness(ws);
        h.run();
        let top_of = |h: &Harness<'_, App>, l: &str| button(h, l).rect().top();
        h.get_all_by_label("api").next().unwrap().click_secondary();
        h.run();
        // At the top level a folder is a collection.
        assert!(top_of(&h, "Run collection") < top_of(&h, "Rename"));
        h.key_press(Key::Escape);
        h.run();

        h.get_all_by_label("a").next().unwrap().click();
        h.run();
        h.get_all_by_label("b").next().unwrap().click_secondary();
        h.run();
        assert!(top_of(&h, "Open in new tab") < top_of(&h, "Rename"));
        button(&h, "Open in new tab").click();
        h.run();
        let tabs: Vec<_> = (h.state().wb.tabs.iter())
            .map(|t| (t.path.clone(), t.preview))
            .collect();
        assert_eq!(tabs, [(a, true), (b.clone(), false)]);
        assert_eq!(h.state().wb.open.as_ref().map(|o| &o.path), Some(&b));
    }

    #[test]
    fn header_names_and_content_types_complete_while_typing() {
        let mut h = with_request("hdr-complete");
        h.state_mut().wb.req_tab = ReqTab::Headers;
        h.run();
        // URL is 0; then the blank row's key and value.
        type_into(&mut h, 1, "content-t");
        shot(&mut h, "50-header-complete");
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(draft(&h).headers[0].key, "Content-Type");
        type_into(&mut h, 2, "json");
        h.get_by_label("application/json").click();
        h.run();
        assert_eq!(draft(&h).headers[0].value, "application/json");
        // Query parameters aren't headers.
        h.state_mut().wb.req_tab = ReqTab::Params;
        h.run();
        type_into(&mut h, 1, "acc");
        assert!(h.query_by_label("Accept").is_none());
    }

    /// A folder's menu groups its formats under Copy as and Export, each a submenu, so the
    /// menu stays short as formats are added; a format from Copy as is on the clipboard
    /// and the menu closes. Exported, OpenAPI is YAML or JSON as the file's name asks, a
    /// Postman collection is a file too, and what a format can't hold is counted, not lost
    /// unsaid.
    #[test]
    fn a_folder_copies_or_exports_itself_in_each_format() {
        let ws = workspace("export-docs");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let get = Request {
            url: "https://api.test/users/:id".into(),
            ..Default::default()
        };
        ws.save_request(&api.join("get user.toml"), &get).unwrap();
        let live = Request {
            method: "WS".into(),
            url: "wss://api.test/live".into(),
            ..Default::default()
        };
        ws.save_request(&api.join("live.toml"), &live).unwrap();
        let mut h = harness(ws);
        h.run();
        h.get_all_by_label("api").next().unwrap().click_secondary();
        h.run();
        assert!(h.query_by_label("OpenAPI").is_none(), "inside Copy as");
        // A submenu's button is labelled with its arrow.
        h.get_by_label("Export ⏵").click();
        h.run();
        shot(&mut h, "t-folder-export-menu");
        for format in [
            "Markdown…",
            "OpenAPI…",
            "Postman collection…",
            "Insomnia…",
            "HAR…",
            "cURL…",
        ] {
            assert!(h.query_by_label(format).is_some(), "{format}");
        }
        h.get_by_label("Copy as ⏵").click();
        h.run();
        assert!(
            h.query_by_label("OpenAPI…").is_none(),
            "one submenu at a time"
        );
        h.get_by_label("OpenAPI").click();
        let copied = (0..4).find_map(|_| {
            h.step();
            (h.output().platform_output.commands.iter()).find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
        });
        assert!(copied.is_some_and(|c| c.starts_with("openapi: 3.1.0\n")));
        h.run();
        assert!(h.query_by_label("Copy as ⏵").is_none(), "the menu closed");
        assert_eq!(
            h.state().wb.status,
            "Copied as OpenAPI; left out 1 it can't describe: streams, gRPC, or a second request to the same method and path"
        );

        let dir = std::env::temp_dir().join(format!("apitool-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        h.state_mut()
            .wb
            .export(&api, Format::OpenApi, &dir.join("api.yaml"));
        assert!(
            h.state().wb.status.contains("left out 1"),
            "{}",
            h.state().wb.status
        );
        let yaml = std::fs::read_to_string(dir.join("api.yaml")).unwrap();
        assert!(yaml.starts_with("openapi: 3.1.0\n") && yaml.contains("/users/{id}:"));
        h.state_mut()
            .wb
            .export(&api, Format::OpenApi, &dir.join("api.json"));
        let json = std::fs::read_to_string(dir.join("api.json")).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc["servers"][0]["url"], "https://api.test");
        h.state_mut()
            .wb
            .export(&api, Format::Markdown, &dir.join("api.md"));
        let md = std::fs::read_to_string(dir.join("api.md")).unwrap();
        assert!(md.starts_with("# api\n"), "{md}");
        assert!(
            h.state().wb.status.starts_with("Saved "),
            "{}",
            h.state().wb.status
        );
        let to = dir.join("api.postman_collection.json");
        h.state_mut().wb.export(&api, Format::Postman, &to);
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&to).unwrap()).unwrap();
        assert!(doc["info"]["schema"].as_str().unwrap().contains("v2.1.0"));
        assert_eq!(doc["item"].as_array().map(Vec::len), Some(1), "{doc}");
        assert!(
            h.state()
                .wb
                .status
                .ends_with("left out 1 WebSocket/SSE/gRPC, which collections can't hold")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_dropped_on_a_binary_body_becomes_the_body() {
        let mut h = with_request("binary-body");
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        h.get_by_label("Binary").click();
        h.run();
        let file = h.state().wb.ws.root.join("photo.png");
        std::fs::write(&file, [0u8; 2048]).unwrap();
        h.input_mut()
            .dropped_files
            .push(std::sync::Arc::new(Dropped(file.clone())));
        h.run();
        shot(&mut h, "51-binary-body");
        let path = file.display().to_string();
        assert_eq!(draft(&h).body, Body::File { path });
        // What will go out, before Send.
        assert!(h.query_by_label_contains("image/png").is_some());
        std::fs::remove_file(&file).unwrap();
        h.run();
        assert!(h.query_by_label_contains("File not found").is_some());
    }

    /// Each part picks its file, not only by typing `@path`; a form's fields send text only.
    #[test]
    fn every_multipart_part_can_pick_a_file() {
        let mut h = with_request("multipart-browse");
        h.state_mut().wb.req_tab = ReqTab::Body;
        let parts = vec![
            KeyValue::new("note", "hi"),
            KeyValue::new("photo", "@a.png"),
        ];
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Multipart {
            parts: parts.clone(),
        };
        h.run();
        assert_eq!(h.query_all_by_label("Choose a file").count(), 2);
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Form { fields: parts };
        h.run();
        assert_eq!(h.query_all_by_label("Choose a file").count(), 0);
    }

    /// Pasted Base64 shows how many bytes go out; Hex then spells the same bytes, and a
    /// typo is flagged before Send.
    #[test]
    fn typed_bytes_switch_between_base64_and_hex_as_the_same_bytes() {
        let mut h = with_request("typed-bytes");
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Base64 {
            text: "SGVsbG8=".into(),
        };
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        assert!(h.query_by_label_contains("5 B as sent").is_some());
        h.get_by_label("Hex").click();
        h.run();
        shot(&mut h, "51-typed-bytes");
        let hex = "48 65 6c 6c 6f".to_owned();
        assert_eq!(draft(&h).body, Body::Hex { text: hex });
        h.get_by_label("Base64").click();
        h.run();
        let text = "SGVsbG8=".to_owned();
        assert_eq!(draft(&h).body, Body::Base64 { text });
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Hex { text: "4".into() };
        h.run();
        assert!(h.query_by_label_contains("odd number").is_some());
    }

    #[test]
    fn the_headers_tab_lists_what_send_adds() {
        let mut h = with_request("auto-headers");
        let draft = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        draft.url = "http://api.test/a".into();
        draft.auth = Auth::Bearer {
            token: "t0k".into(),
        };
        h.state_mut().wb.req_tab = ReqTab::Headers;
        h.run();
        // Folded away until asked for: host, authorization, accept, accept-encoding.
        assert!(h.query_by_label("from Auth").is_none());
        h.get_by_label_contains("added on Send").click();
        h.run();
        shot(&mut h, "52-auto-headers");
        assert!(h.query_by_label("from Auth").is_some());
        // The token stays masked, as on the Auth tab: the screen may be shared.
        let values = |h: &Harness<'_, App>| -> Vec<String> {
            (h.get_all_by_role(Role::TextInput))
                .filter_map(|n| n.value())
                .collect()
        };
        assert!(
            !values(&h).iter().any(|v| v.contains("t0k")),
            "{:?}",
            values(&h)
        );
        let masked = h
            .get_by_role(Role::PasswordInput)
            .value()
            .unwrap_or_default();
        assert!(!masked.is_empty() && !masked.contains("t0k"));
        // More rows of the table above: each in its column.
        let by_value = |h: &Harness<'_, App>, v: &str| {
            let mut fields = h.get_all_by_role(Role::TextInput);
            fields
                .find(|n| n.value().as_deref() == Some(v))
                .unwrap()
                .rect()
                .left()
        };
        let by_hint = |h: &Harness<'_, App>, hint: &str| {
            let mut fields = h.get_all_by_role(Role::TextInput);
            let field = fields.find(|n| n.accesskit_node().placeholder() == Some(hint));
            field.unwrap().rect().left()
        };
        assert_eq!(by_value(&h, "host"), by_hint(&h, "Key"));
        assert_eq!(by_value(&h, "api.test"), by_hint(&h, "Value"));
        // What only says what will go there isn't masked.
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::Digest {
            username: "u".into(),
            password: "p".into(),
        };
        h.run();
        assert!(
            values(&h).iter().any(|v| v.starts_with("Digest … (")),
            "{:?}",
            values(&h)
        );
    }

    /// Filled rows lose their hints; titles over the columns keep saying which is which.
    #[test]
    fn a_filled_table_keeps_its_column_titles() {
        let mut h = with_request("titles");
        h.state_mut().wb.req_tab = ReqTab::Headers;
        h.run();
        assert!(
            h.query_by_label("Key").is_none(),
            "an empty table has its hints"
        );
        h.state_mut().wb.open.as_mut().unwrap().draft.headers = vec![KeyValue::new("X-A", "1")];
        h.run();
        // Each title starts where its column's text does, inside the field's margin.
        let text_left = |h: &Harness<'_, App>, value: &str| {
            let field = (h.get_all_by_role(Role::TextInput))
                .find(|n| n.value().as_deref() == Some(value))
                .unwrap();
            field.rect().left() + 4.0
        };
        for (title, value) in [("Key", "X-A"), ("Value", "1")] {
            let title = h.get_by_label(title).rect().left();
            assert!(
                (title - text_left(&h, value)).abs() < 1.0,
                "{title} {value}"
            );
        }
        h.get_by_label("Description");
    }

    /// An inherited auth names its folder and opens it: where to change it, not just what.
    /// Clicking a folder shows its page in place of the request. What it sets there
    /// reaches the requests inside at once, listed in their tabs with where it's from;
    /// a request takes a row over to change it. An environment's settings and params
    /// arrive the same way, named.
    #[test]
    fn a_folder_page_sets_what_its_requests_inherit() {
        let ws = workspace("folder-page");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let r = ws.create_request(&api, "r").unwrap();
        ws.save_env(Some("dev"), &[], &[]).unwrap();
        let slow = Scope {
            settings: model::Settings {
                timeout_ms: 30_000,
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_scope(Some("dev"), &slow).unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.set_env(Some("dev".into()));
        h.state_mut().wb.activate(r, true);
        h.run();
        // The tree's "api", drawn before the breadcrumb's.
        h.get_all_by_label("api").next().unwrap().click();
        h.run();
        assert!(h.state().wb.folder_shown);
        assert!(
            h.query_by_label("Send request").is_none(),
            "in place of the request"
        );
        h.get_by_label("Headers").click();
        h.run();
        type_into(&mut h, 0, "X-Team");
        type_into(&mut h, 1, "red");
        shot(&mut h, "80-folder-page");
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        let saved = h.state().wb.ws.load_folder(&api).unwrap();
        assert_eq!(saved.scope.headers, [KeyValue::new("X-Team", "red")]);
        h.get_by_label("Settings").click();
        h.run();
        shot(&mut h, "80-folder-settings");

        h.get_by_label("Close the folder settings").click();
        h.run();
        h.state_mut().wb.req_tab = ReqTab::Headers;
        h.run();
        let from = "from collection \"api\"";
        assert!(h.query_by_label(from).is_some());
        shot(&mut h, "81-inherited-headers");
        h.get_by_label("Override").click();
        h.run();
        assert_eq!(draft(&h).headers, [KeyValue::new("X-Team", "red")]);
        assert!(h.query_by_label(from).is_none(), "its own now");

        h.state_mut().wb.req_tab = ReqTab::Settings;
        h.run();
        shot(&mut h, "82-inherited-settings");
        assert!(h.query_by_label("from environment \"dev\"").is_some());
        assert_eq!(draft(&h).effective_settings().timeout_ms, 30_000);

        // Saved in the environment's editor, its params reach the open request.
        let app = h.state_mut();
        app.open_env_editor(Some("dev".into()), &[]);
        let ed = app.wb.env_editor.as_mut().unwrap();
        ed.scope.params.push(KeyValue::new("region", "eu"));
        // Not the Variables tab's blank row: it isn't drawn on this one.
        (ed.tab, app.focus_request) = (FolderTab::Params, None);
        h.run();
        shot(&mut h, "83-env-editor-params");
        modal_save(&mut h);
        assert!(h.state().wb.env_editor.is_none());
        h.state_mut().wb.req_tab = ReqTab::Params;
        h.run();
        assert!(h.query_by_label("from environment \"dev\"").is_some());
        let all = h.state().wb.all_vars();
        assert!(draft(&h).resolved(&all).0.url.ends_with("region=eu"));
    }

    #[test]
    fn inherited_auth_opens_the_folder_that_sets_it() {
        let ws = workspace("inherit-link");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let users = ws.create_folder(&api, "users").unwrap();
        let folder = crate::model::Folder {
            scope: Scope {
                auth: Auth::Bearer { token: "t".into() },
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_folder(&api, &folder).unwrap();
        let r = ws.create_request(&users, "r").unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.activate(r, true);
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.run();
        assert!(
            h.query_by_label_contains("from collection \"api\"")
                .is_some()
        );
        // The nearest folder that sets it, a collection, not the request's own folder.
        h.get_by_label("Collection settings…").click();
        h.run();
        let ed = h.state().wb.folder_editor().unwrap();
        assert!(ed.dir == api && ed.tab == FolderTab::Auth);
        // Not from a folder's own page, with edits of its own. (The request behind it off
        // its Auth tab, so only the page says it.)
        let app = h.state_mut();
        app.wb.req_tab = ReqTab::Params;
        app.wb.open_folder_editor(users);
        (app.wb.folders[app.wb.folder_at].tab, app.focus_request) = (FolderTab::Auth, None);
        h.run();
        assert!(
            h.query_by_label_contains("from collection \"api\"")
                .is_some()
        );
        assert!(h.query_by_label("Collection settings…").is_none());
    }

    /// A body too big for RAM needs a way to disk: Send ▾ asks where (named after the
    /// URL's file), and the pane says where it went instead of showing it.
    #[test]
    fn send_and_download_puts_the_body_in_the_chosen_file() {
        let mut h = with_request("dl");
        let addr = crate::http::tests::serve(|_| ("200 OK".into(), "a,b\n1,2\n".into()));
        let url = format!("http://{addr}/files/report.csv?v=2");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = url;
        h.run();
        h.get_by_label("More send options").click();
        h.run();
        button(&h, "Send and download…").click();
        h.run();
        shot(&mut h, "60-send-and-download");
        let file = h.state().wb.ws.root.join("saved.csv");
        let Some(Dialog::SaveBody {
            path,
            download: true,
            ..
        }) = &mut h.state_mut().wb.dialog
        else {
            panic!("the download dialog should be open");
        };
        assert!(path.ends_with("report.csv"), "named after the URL: {path}");
        *path = file.display().to_string();
        h.key_press(Key::Enter);
        wait(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a,b\n1,2\n");
        let view = h
            .state()
            .wb
            .response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert!(view.text.contains("saved.csv"), "{}", view.text);
    }

    /// An OAuth token outlives the window: saved to the workspace once granted, so the
    /// next start doesn't sign in again. The Auth tab shows it (found from the variables
    /// the grant was sent with), and Forget drops it from the workspace too.
    #[test]
    fn a_granted_oauth_token_is_saved_to_the_workspace() {
        let mut h = with_request("oauth-keep");
        h.state_mut().wb.set_var(None, "cid", "gui", false).unwrap();
        let provider = crate::http::tests::serve(|_| {
            let json = "200 OK\r\ncontent-type: application/json";
            (
                json.into(),
                r#"{"access_token":"gui-1","expires_in":3600}"#.into(),
            )
        });
        {
            let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
            d.url = crate::http::tests::echo_server();
            d.auth = Auth::OAuth2(crate::model::OAuth2 {
                grant: crate::model::Grant::ClientCredentials,
                token_url: format!("http://{provider}/token"),
                client_id: "{{cid}}".into(),
                ..Default::default()
            });
        }
        h.get_by_label("Send").click();
        wait(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        let kept = h.state().wb.ws.load_tokens();
        assert!(kept.contains("gui-1"), "{kept}");

        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.run();
        // 3600 s less the 30 s refetch margin, rounded up.
        assert!(h.query_by_label("Token gui-1, expires in 60 min").is_some());
        button(&h, "Forget").click();
        h.run();
        assert!(h.query_by_label_contains("Token gui-1").is_none());
        let kept = h.state().wb.ws.load_tokens();
        assert!(!kept.contains("gui-1"), "{kept}");
        // Picked under the secret, for providers that take the client only that way.
        h.get_by_label("Basic Auth header").click();
        h.run();
        assert!(matches!(&draft(&h).auth, Auth::OAuth2(o) if o.basic_auth));
    }

    #[test]
    fn repeat_sends_again_on_its_interval_until_stopped() {
        let mut h = with_request("repeat");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = crate::http::tests::echo_server();
        h.run();
        let before = h.state().wb.history.len();
        let send = h.get_by_label("Send").rect();
        // Beside Send, on its row.
        let more = h.get_by_label("More send options");
        assert!((more.rect().center().y - send.center().y).abs() < 4.0);
        more.click();
        h.run();
        h.get_by_label("Repeat every").click();
        // Steps, not `run`: a repeat keeps asking to be woken, and `run` waits for quiet.
        let back =
            |n: usize| move |app: &App| app.wb.pending.is_empty() && app.wb.history.len() == n;
        wait_live(&mut h, back(before + 1));
        assert!(h.query_by_label("Stop repeat").is_some());
        // Nothing more until the interval is up; then the same request again.
        h.step();
        assert_eq!(h.state().wb.history.len(), before + 1);
        h.state_mut().wb.repeat.as_mut().unwrap().next = Instant::now();
        wait_live(&mut h, back(before + 2));
        h.get_by_label("Stop repeat").click();
        h.run();
        assert!(h.state().wb.repeat.is_none());
        h.get_by_label("Send");
    }

    /// Save as forks a variant without touching the original, and the copy picks up what
    /// its new folder passes down.
    #[test]
    fn save_as_forks_the_edits_and_leaves_the_original_as_saved() {
        let mut h = with_request("save-as");
        let ws = h.state().wb.ws.clone();
        let team = ws.collections().join("team");
        let folder = crate::model::Folder {
            vars: vec![KeyValue::new("tenant", "t1")],
            ..Default::default()
        };
        ws.save_folder(&team, &folder).unwrap();
        let original = h.state().wb.open.as_ref().unwrap().path.clone();
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://api.test/v2".into();
        h.run();
        h.get_by_label("More save options").click();
        h.run();
        button(&h, "Save as…").click();
        h.run();
        let Some(Dialog::Name { name, kind, .. }) = &mut h.state_mut().wb.dialog else {
            panic!("the save-as dialog should be open");
        };
        assert_eq!(name, "r copy", "free by default, next to the original");
        let NameKind::SaveAs { folder, .. } = kind else {
            panic!("save as")
        };
        assert_eq!(*folder, ws.collections(), "in the original's folder");
        *folder = team.clone();
        *name = "r v2".into();
        h.key_press(Key::Enter);
        h.run();
        shot(&mut h, "61-saved-as");

        assert!(h.state().wb.dialog.is_none());
        let copy = ws.request_path("team/r v2").unwrap();
        assert_eq!(copy.parent(), Some(team.as_path()));
        assert_eq!(ws.load_request(&copy).unwrap().url, "http://api.test/v2");
        assert_eq!(ws.load_request(&original).unwrap().url, "", "kept as saved");
        let open = h.state().wb.open.as_ref().unwrap();
        assert_eq!(open.path, copy, "the tab follows the copy");
        assert!(!open.dirty());
        assert_eq!(open.draft.inherited.vars.get("tenant").unwrap(), "t1");
        assert_eq!(h.state().wb.tabs.len(), 1);

        // A name taken in that folder is no obstacle: names aren't keys, so it's a second
        // request of that name, and the first one stays as it was.
        h.get_by_label("More save options").click();
        h.run();
        button(&h, "Save as…").click();
        h.run();
        if let Some(Dialog::Name { name, kind, .. }) = &mut h.state_mut().wb.dialog
            && let NameKind::SaveAs { folder, .. } = kind
        {
            *folder = ws.collections();
            *name = "r".into();
        }
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none());
        let second = h.state().wb.open.as_ref().unwrap().path.clone();
        assert!(second != original && second.parent() == original.parent());
        assert_eq!(h.state().wb.name_of(&second), "r");
        assert_eq!(ws.load_request(&second).unwrap().url, "http://api.test/v2");
        assert_eq!(ws.load_request(&original).unwrap().url, "");
    }

    /// A 10 MB body took 3.6 GB to lay out for editing. Past MAX_EDIT it gets a note
    /// instead, and a paste that big goes in at the cursor without reaching the editor.
    #[test]
    fn a_body_too_big_to_edit_gets_a_note_and_a_big_paste_still_lands() {
        let mut h = with_request("big-body");
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json { text: "ab".into() };
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        let id = egui::Id::new("body");
        h.ctx.memory_mut(|m| m.request_focus(id));
        h.run();
        let mut state = egui::TextEdit::load_state(&h.ctx, id).expect("the editor has focus");
        let between = egui::text::CCursorRange::one(egui::text::CCursor::new(1));
        state.cursor.set_char_range(Some(between));
        state.store(&h.ctx, id);
        let big = "x".repeat(crate::varedit::MAX_EDIT);
        h.event(egui::Event::Paste(big.clone()));
        h.run();
        let Body::Json { text } = &draft(&h).body else {
            panic!("still a JSON body");
        };
        assert!(*text == format!("a{big}b"), "pasted at the cursor");
        assert!(h.query_by_label_contains("too big to edit").is_some());
        shot(&mut h, "62-too-big-to-edit");
        // The editor would have moved its cursor past what it inserted (and laid it all out).
        let state = egui::TextEdit::load_state(&h.ctx, id).unwrap();
        assert_eq!(
            state.cursor.char_range(),
            Some(between),
            "the editor never saw it"
        );

        h.get_all_by_label("Clear").last().unwrap().click();
        h.run();
        assert_eq!(
            draft(&h).body,
            Body::Json {
                text: String::new()
            }
        );
        assert!(h.query_by_label_contains("too big to edit").is_none());
    }

    /// On a live WebSocket: a message saved in the request comes back from its list, hex
    /// beside Send goes out as bytes, and the log narrows to received messages and to text.
    #[test]
    fn stream_messages_are_saved_and_the_log_filtered() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Ok(mut ws) = tungstenite::accept(s) else {
                        return;
                    };
                    while let Ok(m) = ws.read() {
                        if (m.is_text() || m.is_binary()) && ws.send(m).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let ws = workspace("stream-filter");
        let path = ws.create_request(&ws.collections(), "socket").unwrap();
        let req = Request {
            method: "WS".into(),
            url: format!("ws://{addr}/"),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.activate(path, true);
        h.run();
        h.get_by_label("Connect").click();
        let received = |n: usize| {
            move |app: &App| {
                let events = app
                    .wb
                    .stream
                    .as_ref()
                    .map(|s| s.events())
                    .unwrap_or_default();
                events
                    .iter()
                    .filter(|(_, e)| matches!(e, Event::In(_)))
                    .count()
                    == n
            }
        };
        let say = |h: &mut Harness<'_, App>, text: &str, n: usize| {
            h.state_mut().wb.compose.text = text.into();
            h.run();
            button(h, "Send").click();
            wait_live(h, received(n));
        };
        wait_live(&mut h, |app| {
            app.wb.stream.as_ref().is_some_and(|s| s.outgoing.is_some())
        });
        say(&mut h, "hello alpha", 1);
        h.get_by_label("Save this message in the request").click();
        h.run();
        assert_eq!(draft(&h).messages, ["hello alpha"]);
        say(&mut h, "beta", 2);
        assert_eq!(
            h.get_all_by_label("hello alpha").count(),
            2,
            "sent and echoed"
        );
        // Each row at its time of day ("14:03:07.250"), to line up with the server's logs.
        // A label's text is its accesskit value.
        let clocks = (h.get_all_by_role(Role::Label))
            .filter_map(|n| n.value())
            .filter(|l| l.len() == 12 && l.as_bytes()[2] == b':' && l.as_bytes()[8] == b'.')
            .count();
        assert!(clocks >= 5, "open, two out, two in: {clocks}");
        // Hex: the box goes out as the bytes it spells, one binary message; a typo stays
        // in the box with the reason, instead of going out as something else.
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("Text");
        h.get(picker).click();
        h.run();
        h.get_by_label("Hex").click();
        h.run();
        say(&mut h, "de ad", 3);
        let bytes = "<binary, 2 bytes> de ad";
        assert_eq!(h.get_all_by_label(bytes).count(), 2, "sent and echoed");
        h.state_mut().wb.compose.text = "de a".into();
        button(&h, "Send").click();
        h.run_steps(2);
        assert!(
            h.state().wb.compose.error.contains("Not hex"),
            "{}",
            h.state().wb.compose.error
        );
        // A message opened whole has its own Close: finding the row again to click it
        // twice is the only other way.
        h.get_all_by_label("beta").last().unwrap().click();
        h.run();
        assert!(h.state().wb.stream.as_ref().unwrap().selected.is_some());
        h.get_by_label("Close").click();
        h.run();
        assert!(h.state().wb.stream.as_ref().unwrap().selected.is_none());

        h.get_by_label("Received only").click();
        h.run();
        assert_eq!(h.get_all_by_label("hello alpha").count(), 1);
        assert_eq!(h.get_all_by_label("beta").count(), 1);
        let filter = h
            .get_all_by_role(Role::TextInput)
            .find(|n| n.accesskit_node().placeholder() == Some("Filter messages"));
        filter.unwrap().click();
        h.run();
        let filter = h
            .get_all_by_role(Role::TextInput)
            .find(|n| n.accesskit_node().placeholder() == Some("Filter messages"));
        filter.unwrap().type_text("ALPHA");
        h.run();
        shot(&mut h, "93-stream-filter");
        assert_eq!(h.get_all_by_label("hello alpha").count(), 1);
        assert_eq!(h.query_all_by_label("beta").count(), 0);

        h.state_mut().wb.compose.text.clear();
        h.get_by_label("Saved messages (1)").click();
        h.run();
        shot(&mut h, "94-saved-messages");
        let by = egui_kittest::kittest::By::new().role(Role::Button);
        h.get(by.label("hello alpha")).click();
        h.run();
        assert_eq!(h.state().wb.compose.text, "hello alpha");
    }

    /// A row in the Vars tab, sent as the user would, lands in the selected environment.
    #[test]
    fn the_vars_tab_sets_an_environment_variable_from_the_response() {
        let mut h = with_request("vars");
        let url = format!("{}/x", crate::http::tests::echo_server());
        h.state_mut().wb.open.as_mut().unwrap().draft.url = url;
        h.get_by_label("Vars").click();
        h.run();
        type_into(&mut h, 1, "path");
        type_into(&mut h, 2, "res.body.split(' ')[1]");
        shot(&mut h, "92-vars-tab");
        let rows = &draft(&h).response_vars;
        assert_eq!(
            (rows[0].key.as_str(), rows[0].value.as_str()),
            ("path", "res.body.split(' ')[1]")
        );
        h.get_by_label("Send").click();
        wait(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        assert_eq!(
            h.state().wb.vars.get("path").map(String::as_str),
            Some("/users/x")
        );
        let saved = h.state().wb.ws.env_vars(Some("dev")).unwrap();
        assert_eq!(
            saved.get("path").map(String::as_str),
            Some("/users/x"),
            "kept in dev"
        );
    }

    /// Text selected in the URL bar and right-clicked: encoded and decoded in place, then
    /// stored as a new global and as an existing environment variable, in the workspace on
    /// disk, with the URL left as it was.
    #[test]
    fn a_selection_is_encoded_decoded_and_stored_as_a_variable() {
        let mut h = with_request("sel-menu");
        type_into(&mut h, 0, "http://h.test/?q=a b");
        let url = |h: &Harness<'_, App>| draft(h).url.clone();
        assert_eq!(url(&h), "http://h.test/?q=a b");
        // `n` characters from `from`, picked from the keyboard.
        let select = |h: &mut Harness<'_, App>, from: usize, n: usize| {
            text_input(h, 0).click();
            h.run();
            h.key_press(Key::Home);
            (0..from).for_each(|_| h.key_press(Key::ArrowRight));
            (0..n).for_each(|_| h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowRight));
            h.run();
        };
        let selection = |h: &Harness<'_, App>| {
            let state = egui::TextEdit::load_state(&h.ctx, egui::Id::new("url")).unwrap();
            let range = state.cursor.char_range().unwrap().as_sorted_char_range();
            (range.start.0, range.end.0)
        };
        // Press and release in frames of their own, as by hand: egui moves the cursor on the
        // press, and the release opens the menu.
        let click = |h: &mut Harness<'_, App>, pos: egui::Pos2, button: egui::PointerButton| {
            h.hover_at(pos);
            for pressed in [true, false] {
                let modifiers = Modifiers::NONE;
                h.event(egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                });
                h.run();
            }
        };
        let right_click = |h: &mut Harness<'_, App>| {
            let at = text_input(h, 0).rect().center();
            click(h, at, egui::PointerButton::Secondary);
        };
        let pick = |h: &mut Harness<'_, App>, label: &str| {
            let by = egui_kittest::kittest::By::new().role(Role::Button);
            let at = h.get(by.label_contains(label)).rect().center();
            click(h, at, egui::PointerButton::Primary);
        };
        let menu = |h: &mut Harness<'_, App>, path: &[&str]| {
            right_click(h);
            path.iter().for_each(|label| pick(h, label));
        };
        select(&mut h, 17, 3);
        right_click(&mut h);
        shot(&mut h, "93-selection-menu");
        assert_eq!(
            selection(&h),
            (17, 20),
            "the right-click kept the selection"
        );
        pick(&mut h, "Encode URI component");
        assert_eq!(url(&h), "http://h.test/?q=a%20b");
        // What was encoded stays selected, so it decodes right back.
        menu(&mut h, &["Decode URI component"]);
        assert_eq!(url(&h), "http://h.test/?q=a b");

        menu(&mut h, &["Set as variable in Globals", "New variable…"]);
        assert!(matches!(
            &h.state().wb.dialog,
            Some(Dialog::Name { kind: NameKind::NewVar { env: None, value, secret: true }, .. }) if value == "a b"
        ));
        h.event(egui::Event::Text("q".into()));
        h.run();
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none(), "{}", h.state().wb.status);
        let ws = &h.state().wb.ws;
        let (shared, secret) = ws.load_env(None).unwrap();
        assert!(shared.is_empty(), "a new value stays on this machine");
        assert_eq!(secret, [KeyValue::new("q", "a b")]);

        select(&mut h, 7, 6);
        menu(&mut h, &["Set as variable in dev", "host"]);
        assert_eq!(h.state().wb.vars["host"], "h.test");
        let (shared, secret) = h.state().wb.ws.load_env(Some("dev")).unwrap();
        assert_eq!(shared, [KeyValue::new("host", "h.test")], "still shared");
        assert!(secret.is_empty());
        assert_eq!(url(&h), "http://h.test/?q=a b", "the URL is left as it was");

        // Not from the environment editor's own fields: its Save would write back what it
        // loaded, over the value just set.
        h.state_mut().open_env_editor(Some("dev".into()), &[]);
        h.run();
        let at = (h.get_all_by_role(Role::TextInput))
            .find(|n| n.value().as_deref() == Some("host"))
            .unwrap()
            .rect()
            .center();
        click(&mut h, at, egui::PointerButton::Secondary);
        assert!(h.query_by_label("Cut").is_some(), "the menu is open");
        let set = h.query_all_by_label_contains("Set as variable").count();
        assert_eq!(set, 0, "no Set as variable under the environment editor");
    }

    /// Variables, headers and every other key/value table reorder by dragging a row's grip,
    /// as Postman's do: the order is what a later variable overrides and what's sent. The
    /// row moves whole (ticked or not, its description), never below the blank row, and the
    /// columns still line up with rows that have no grip.
    #[test]
    fn a_key_value_row_is_dragged_to_a_new_place() {
        let kv = |k: &str, on: bool| KeyValue {
            enabled: on,
            description: format!("about {k}"),
            ..KeyValue::new(k, "v")
        };
        let inherited = (Source::Globals, KeyValue::new("base", "v"));
        let rows = vec![kv("a", true), kv("b", false), kv("c", true)];
        let mut h = Harness::new_ui_state(
            |ui, rows: &mut Vec<KeyValue>| {
                ui.set_width(700.0);
                kv_table(ui, "env-shared", rows, &HashMap::new(), true);
                inherited_rows(ui, &[&inherited]);
            },
            rows,
        );
        h.run();
        let keys = |h: &Harness<'_, Vec<KeyValue>>| -> Vec<(String, bool, String)> {
            let row = |r: &KeyValue| (r.key.clone(), r.enabled, r.description.clone());
            h.state().iter().map(row).collect()
        };
        let want = |order: [(&str, bool); 3]| -> Vec<(String, bool, String)> {
            let row = |(k, on): (&str, bool)| (k.to_owned(), on, format!("about {k}"));
            order.into_iter().map(row).collect()
        };
        // One grip per real row: the blank row and the inherited one have none.
        let grips = |h: &Harness<'_, Vec<KeyValue>>| -> Vec<egui::Pos2> {
            (h.get_all_by_label("Drag to change the order"))
                .map(|n| n.rect().center())
                .collect()
        };
        assert_eq!(grips(&h).len(), 3);
        let drag = |h: &mut Harness<'_, Vec<KeyValue>>, from: usize, to: egui::Pos2| {
            let from = grips(h)[from];
            h.drag_at(from);
            h.run();
            h.hover_at(from + egui::vec2(0.0, (to.y - from.y).signum() * 12.0));
            h.run();
            h.hover_at(to);
            h.run();
            h.drop_at(to);
            h.run();
        };
        // The first row to just past the middle of the second: down one.
        let to = grips(&h)[1] + egui::vec2(0.0, 4.0);
        drag(&mut h, 0, to);
        assert_eq!(keys(&h), want([("b", false), ("a", true), ("c", true)]));
        // The last to above the first.
        let to = grips(&h)[0] - egui::vec2(0.0, 4.0);
        drag(&mut h, 2, to);
        assert_eq!(keys(&h), want([("c", true), ("b", false), ("a", true)]));
        // Far below the table, onto the inherited row: last, the blank row still after it.
        let below = h.get_by_label("Override").rect().center();
        drag(&mut h, 0, below);
        assert_eq!(keys(&h), want([("b", false), ("a", true), ("c", true)]));
        // The inherited row's key starts where the table's keys do.
        let left = |text: &str| -> f32 {
            let texts = painted_texts(&h);
            texts.iter().find(|(s, ..)| s == text).unwrap().1.left()
        };
        assert_eq!(left("a"), left("base"));
    }

    /// The runner runs what's ticked in the order dragged to, stops at the first failure
    /// when asked, keeps its order for next time (until Reset) and exports what it ran.
    #[test]
    fn the_runner_runs_the_ticked_requests_in_the_order_set() {
        let ws = workspace("run-order");
        let top = ws.collections();
        let base = crate::http::tests::echo_server();
        for (name, url) in [
            ("a", format!("{base}/a")),
            ("b", format!("{base}/b")),
            ("c", "http://127.0.0.1:1/c".into()),
        ] {
            let path = ws.create_request(&top, name).unwrap();
            let req = Request {
                url,
                ..Default::default()
            };
            ws.save_request(&path, &req).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.open_runner(top.clone());
        h.run();
        let order = |h: &Harness<'_, App>| -> Vec<(String, bool)> {
            let view = h.state().wb.runner.as_ref().unwrap();
            let named = |(p, on): &(PathBuf, bool)| (h.state().wb.ws.display_name(p), *on);
            view.order.iter().map(named).collect()
        };
        let row = |name: &str, on: bool| (name.to_owned(), on);
        let by = egui_kittest::kittest::By::new().role(Role::CheckBox);
        h.get(by.label("b")).click();
        h.run();
        // A row by its grip to just past the middle of another: down, then up.
        let drag = |h: &mut Harness<'_, App>, from: usize, onto: usize, dy: f32| {
            let grips: Vec<_> = (h.get_all_by_label("Drag to change the order"))
                .map(|n| n.rect().center())
                .collect();
            let (from, to) = (grips[from], grips[onto] + egui::vec2(0.0, dy));
            h.drag_at(from);
            h.run();
            h.hover_at(from + egui::vec2(0.0, dy.signum() * 12.0));
            h.run();
            h.hover_at(to);
            h.run();
            shot(h, "90-runner-order");
            h.drop_at(to);
            h.run();
        };
        drag(&mut h, 0, 1, 4.0);
        assert_eq!(order(&h), [row("b", false), row("a", true), row("c", true)]);
        drag(&mut h, 2, 0, -4.0);
        assert_eq!(order(&h), [row("c", true), row("b", false), row("a", true)]);

        let run = |h: &mut Harness<'_, App>| -> Vec<String> {
            // Exactly: the toolbar's "Run all collections" contains it.
            let by = egui_kittest::kittest::By::new().role(Role::Button);
            h.get(by.label("Run")).click();
            for _ in 0..500 {
                h.step();
                let view = h.state().wb.runner.as_ref().unwrap();
                if let Some(run) = view.run.as_ref().filter(|r| !r.running()) {
                    return run.items.iter().map(|i| i.name.clone()).collect();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the run didn't finish");
        };
        assert_eq!(run(&mut h), ["c", "a"], "c fails to connect, a still runs");
        h.run();
        assert!(
            h.query_by_label("1 failed request").is_some(),
            "not 1 failed requests"
        );
        h.get_by_label("Stop at the first failure").click();
        h.run();
        assert_eq!(run(&mut h), ["c"]);
        h.run();
        shot(&mut h, "91-runner-bail");

        let report = std::env::temp_dir().join(format!("apitool-run-{}.xml", std::process::id()));
        h.state_mut().wb.export_run(&report);
        let xml = std::fs::read_to_string(&report).unwrap();
        let _ = std::fs::remove_file(&report);
        assert!(xml.contains(r#"<testsuite name="c #1" tests="1" failures="0" errors="1""#));
        assert_eq!(xml.matches("<testsuite ").count(), 1, "{xml}");

        let kept = [row("c", true), row("b", false), row("a", true)];
        // Kept by key (the id), which a rename leaves alone.
        let ws = &h.state().wb.ws;
        let named =
            |(key, on): &(String, bool)| (ws.display_name(&ws.request_path(key).unwrap()), *on);
        let saved: Vec<_> = h.state().wb.run_orders[""].iter().map(named).collect();
        assert_eq!(saved, kept);
        h.state_mut().wb.runner = None;
        h.state_mut().wb.open_runner(top);
        h.run();
        assert_eq!(order(&h), kept, "kept for next time");
        h.get_by_label("Reset to the tree's order, all ticked")
            .click();
        h.run();
        assert_eq!(order(&h), [row("a", true), row("b", true), row("c", true)]);
        assert!(
            h.state().wb.run_orders.is_empty(),
            "the tree's order needs no entry"
        );
    }

    /// The runner's options as a user sets them: with Keep variable values off, what the
    /// run's scripts set stays out of the environment on disk, and on, it lands there; with
    /// Save responses a result opens on what the server answered; Run again runs what the
    /// results ran, though the ticks changed since. The options stay with the scope.
    #[test]
    fn the_runner_options_keep_variables_save_responses_and_run_again() {
        let ws = workspace("run-options");
        let top = ws.collections();
        let base = crate::http::tests::echo_server();
        for name in ["first", "second"] {
            let path = ws.create_request(&top, name).unwrap();
            let req = Request {
                url: format!("{base}/{name}"),
                tests: format!(r#"pm.environment.set("last", "{name}");"#),
                ..Default::default()
            };
            ws.save_request(&path, &req).unwrap();
        }
        ws.save_env(Some("dev"), &[], &[]).unwrap();
        ws.save_state(&State {
            active_env: Some("dev".into()),
            ..Default::default()
        });
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.open_runner(top.clone());
        h.run();
        // The run this click starts, not the one already shown; 15 s, as other builds may
        // be loading the machine (5 s once ran out).
        let run = |h: &mut Harness<'_, App>, label: &str| -> Vec<String> {
            let before = h.state().wb.next_run_id;
            // Exactly: the toolbar's "Run all collections" contains "Run".
            let by = egui_kittest::kittest::By::new().role(Role::Button);
            h.get(by.label(label)).click();
            for _ in 0..1500 {
                h.step();
                let view = h.state().wb.runner.as_ref().unwrap();
                let ended = |r: &&RunState| r.id > before && !r.running();
                if let Some(run) = view.run.as_ref().filter(ended) {
                    return run.items.iter().map(|i| i.name.clone()).collect();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the run didn't finish");
        };
        let last = |h: &Harness<'_, App>| {
            let dev = h.state().wb.ws.env_vars(Some("dev")).unwrap();
            dev.get("last").cloned()
        };

        h.get_by_label("Keep variable values").click();
        h.get_by_label("Save responses").click();
        h.run();
        assert_eq!(run(&mut h, "Run"), ["first", "second"]);
        h.run();
        assert_eq!(last(&h), None, "not kept");
        assert_eq!(h.state().wb.vars.get("last"), None);

        // The result's name opens what the server answered (the echo server's request line).
        // The last: the sidebar's row comes first.
        let result = |h: &Harness<'_, App>| {
            let by = egui_kittest::kittest::By::new().role(Role::Button);
            h.get_all(by.label("second")).last().unwrap().click();
        };
        result(&h);
        h.run();
        shot(&mut h, "95-runner-response");
        assert!(
            h.query_by_label_contains("GET /users/second HTTP/1.1")
                .is_some()
        );
        result(&h);
        h.run();
        assert!(h.query_by_label_contains("GET /users/second").is_none());

        let by = egui_kittest::kittest::By::new().role(Role::CheckBox);
        h.get(by.label("first")).click();
        h.run();
        assert_eq!(run(&mut h, "Run again"), ["first", "second"]);
        assert_eq!(run(&mut h, "Run"), ["second"], "the ticks as they are now");

        let want = RunOptions {
            keep_vars: false,
            save_responses: true,
            ..Default::default()
        };
        h.state().wb.save_state();
        assert_eq!(h.state().wb.ws.load_state().run_options[""], want);
        h.state_mut().wb.runner = None;
        h.state_mut().wb.open_runner(top);
        h.run();
        assert_eq!(h.state().wb.runner.as_ref().unwrap().options, want);

        h.get_by_label("Keep variable values").click();
        h.run();
        assert_eq!(run(&mut h, "Run"), ["second"]);
        h.run();
        assert_eq!(last(&h).as_deref(), Some("second"), "kept");
    }

    /// Another kind of request opens on its main tab, not on the tab read in the last one
    /// (a gRPC call on Message, not Metadata); between HTTP requests the tab stays.
    #[test]
    fn another_kind_of_request_opens_on_its_main_tab() {
        let ws = workspace("kind-tab");
        let top = ws.collections();
        let [a, b, call] = ["a", "b", "call"].map(|n| ws.create_request(&top, n).unwrap());
        let grpc = Request {
            method: "GRPC".into(),
            ..Default::default()
        };
        ws.save_request(&call, &grpc).unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.activate(a, true);
        h.state_mut().wb.req_tab = ReqTab::Headers;
        h.state_mut().wb.activate(b.clone(), true);
        assert!(h.state().wb.req_tab == ReqTab::Headers, "HTTP to HTTP");
        h.state_mut().wb.activate(call, true);
        assert!(h.state().wb.req_tab == ReqTab::Body, "gRPC's Message");
        h.state_mut().wb.activate(b, true);
        assert!(h.state().wb.req_tab == ReqTab::Params);
    }

    /// The folder editor keeps one size across its tabs: centred, a shorter tab moved the
    /// whole window, and the tabs out from under the pointer.
    #[test]
    fn the_folder_editor_stays_put_across_its_tabs() {
        let ws = workspace("folder-tabs");
        let dir = ws.create_folder(&ws.collections(), "f").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.open_folder_editor(dir);
        h.run();
        let at = |h: &Harness<'_, App>| h.get_by_label("Docs").rect().top();
        // From the second frame: a new window learns its size in its first.
        h.get_by_label("Variables").click();
        h.run();
        let first = at(&h);
        for tab in ["Auth", "Scripts", "Docs", "Variables"] {
            h.get_by_label(tab).click();
            h.run();
            assert_eq!(at(&h), first, "moved on {tab}");
        }
    }

    /// Ctrl+K with nothing typed starts where one goes most, the open tabs in their order,
    /// then environments and actions; it listed the 12 shortest labels.
    #[test]
    fn ctrl_k_starts_from_the_open_tabs() {
        let ws = workspace("switch-start");
        let top = ws.collections();
        let (zeta, yak) = (
            ws.create_request(&top, "zeta").unwrap(),
            ws.create_request(&top, "yak").unwrap(),
        );
        ws.create_request(&top, "b").unwrap();
        ws.save_env(Some("prod"), &[], &[]).unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.activate(zeta.clone(), true);
        h.state_mut().wb.activate(yak, true);
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::K);
        h.run();
        assert!(
            h.query_by_label("prod").is_some(),
            "environments are listed"
        );
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(
            h.state().wb.open.as_ref().map(|o| o.path.clone()),
            Some(zeta)
        );
    }

    #[test]
    fn ctrl_k_jumps_to_a_request_folder_or_environment_from_the_keyboard() {
        let ws = workspace("switch");
        let top = ws.collections();
        let gets: Vec<PathBuf> = (["admin", "users"].iter())
            .map(|folder| {
                let dir = ws.create_folder(&top, folder).unwrap();
                ws.create_request(&dir, "get user").unwrap()
            })
            .collect();
        ws.save_env(Some("prod"), &[], &[]).unwrap();
        let order = ws.create_request(&top, "fetch one").unwrap();
        let url = "{{baseUrl}}/orders/:id";
        let req = Request {
            url: url.into(),
            ..Default::default()
        };
        ws.save_request(&order, &req).unwrap();
        let mut h = harness(ws);
        h.run();
        // Whether a URL was shown as what a request was found by.
        let switch = |h: &mut Harness<'_, App>, text: &str, downs: usize| {
            h.key_press_modifiers(Modifiers::COMMAND, Key::K);
            h.run();
            let hint = Some("Go to a request, folder, environment or action");
            (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == hint)
                .unwrap()
                .type_text(text);
            h.run();
            for _ in 0..downs {
                h.key_press(Key::ArrowDown);
                h.run();
            }
            shot(h, "53-switcher");
            let by_url = h.query_by_label(url).is_some();
            h.key_press(Key::Enter);
            h.run();
            by_url
        };
        let open = |h: &Harness<'_, App>| h.state().wb.open.as_ref().map(|o| o.path.clone());
        // Scattered letters across the folder and the name.
        switch(&mut h, "adm get", 0);
        assert_eq!(open(&h).as_ref(), Some(&gets[0]));
        assert!(h.state().wb.dialog.is_none());
        // Same name in two folders: the second one is a ↓ away.
        switch(&mut h, "get user", 1);
        assert_eq!(open(&h).as_ref(), Some(&gets[1]));
        switch(&mut h, "prod", 0);
        assert_eq!(h.state().wb.active_env.as_deref(), Some("prod"));
        // Actions do what their buttons do, saved state included.
        switch(&mut h, "network", 0);
        assert!(h.state().wb.settings && h.state().wb.settings_tab == SettingsTab::Network);
        h.state_mut().wb.settings = false;
        switch(&mut h, "side by", 0);
        assert!(!h.state().wb.side_by_side && h.state().wb.ws.load_state().stacked);
        switch(&mut h, "new req", 0);
        assert!(matches!(
            h.state().wb.dialog,
            Some(Dialog::Name {
                kind: NameKind::NewRequest(_),
                ..
            })
        ));
        h.state_mut().wb.dialog = None;
        // A folder opens its settings; it ranks above the longer "users/get user".
        switch(&mut h, "users", 0);
        let editing = h.state().wb.folder_editor().map(|f| f.dir.clone());
        assert_eq!(editing, Some(top.join("users")));
        h.state_mut().wb.folders.clear();
        assert!(!switch(&mut h, "", 0), "nothing typed lists no URLs");
        // Scattered letters would find most URLs.
        assert!(!switch(&mut h, "rdr:i", 0));
        assert!(h.query_by_label("Nothing matches.").is_some());
        h.state_mut().wb.dialog = None;
        // Nothing in its name says "orders".
        assert!(switch(&mut h, "url}}/Orders", 0), "in any case");
        assert_eq!(open(&h), Some(order));
    }

    #[test]
    fn raw_sticks_to_the_content_type_it_was_chosen_for() {
        let mut h = with_request("raw-pref");
        let url = crate::http::tests::json_server(r#"{"a":1}"#.into());
        h.state_mut().wb.open.as_mut().unwrap().draft.url = url;
        let pretty = |app: &App| match app.wb.response.as_ref().map(|s| &s.result) {
            Some(Ok(view)) => Some(view.pretty),
            _ => None,
        };
        let send = |h: &mut Harness<'_, App>| {
            h.state_mut().wb.response = None;
            h.get_by_label("Send").click();
            wait(h, |app| pretty(app).is_some());
        };
        send(&mut h);
        assert_eq!(pretty(h.state()), Some(true), "JSON opens pretty at first");
        h.get_by_label("Raw").click();
        h.run();
        let kept = vec!["application/json".to_owned()];
        assert_eq!(h.state().wb.ws.load_state().raw_types, kept);
        send(&mut h);
        assert_eq!(
            pretty(h.state()),
            Some(false),
            "the next JSON response opens raw"
        );
        h.get_by_label("Pretty").click();
        h.run();
        send(&mut h);
        assert_eq!(pretty(h.state()), Some(true));
        assert!(h.state().wb.ws.load_state().raw_types.is_empty());
        // A past response picked from History opens the same way as a new one.
        h.get_by_label("Raw").click();
        h.run();
        h.get_by_label_contains("History: ").click();
        h.run();
        let by = egui_kittest::kittest::By::new().label_contains("200  ·");
        h.query_all(by).next().unwrap().click();
        h.run();
        let shown = h.state().wb.response.as_ref().unwrap();
        assert!(shown.past.is_some(), "a past response is shown");
        assert_eq!(pretty(h.state()), Some(false));
        // The type, not its parameters: a charset doesn't make another kind of body.
        let head = http::Response {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            elapsed: Duration::ZERO,
            headers: vec![(
                "Content-Type".into(),
                "Application/JSON; charset=utf-8".into(),
            )],
            body: String::new(),
            truncated: false,
            sent: Default::default(),
            bytes: None,
        };
        assert_eq!(media_type(&head), "application/json");
    }

    /// 10-30: a `+` left of a line number filters to that value's path, with every array
    /// index as `[*]`: clicked on one market's createdAt, it lists them all.
    #[test]
    fn the_plus_by_a_line_filters_to_its_value() {
        let mut h = with_request("json-pick");
        let body = r#"{"code":0,"message":"success","data":{"items":[
            {"market":{"id":"019f69d0-2d23-7645-bfd2-b589ef44a2f5","createdAt":1784186678563374639}},
            {"market":{"id":"b","createdAt":2}}]}}"#;
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), "application/json".into())],
                body: body.into(),
                truncated: false,
                sent: Default::default(),
                bytes: None,
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        // Lines 2 to 9 hold values; the 8th button is line 9's, "createdAt".
        let plus: Vec<_> = h.get_all_by_label("Filter to this value").collect();
        assert!(plus.len() >= 8, "{}", plus.len());
        plus[7].click();
        h.run();
        let view = (h.state().wb.response.as_ref().unwrap().result.as_ref()).unwrap();
        assert_eq!(view.applied, "$.data.items[*].market.createdAt");
        assert_eq!(view.text, "[\n  1784186678563374639,\n  2\n]");
        assert_eq!(h.state().wb.recent_filters[0], view.applied);
        // Filtered, the lines aren't the body's: no `+` until it's whole again.
        let by = egui_kittest::kittest::By::new().label("Filter to this value");
        assert_eq!(h.query_all(by).count(), 0);
    }

    #[test]
    fn a_json_filter_narrows_the_body_but_save_keeps_it_whole() {
        let mut h = with_request("json-filter");
        let body = r#"{"items":[{"id":1},{"id":2}]}"#;
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), "application/json".into())],
                body: body.into(),
                truncated: false,
                sent: Default::default(),
                bytes: None,
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        let view = |h: &Harness<'_, App>| {
            let shown = h.state().wb.response.as_ref().unwrap();
            let view = shown.result.as_ref().unwrap();
            (view.text.clone(), view.raw().to_owned())
        };
        let hint = Some("Filter: $.items[*].id");
        // Found by its placeholder, which stays until something is typed.
        for step in 0..2 {
            let field = (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == hint)
                .unwrap();
            // In two goes: "$.items" applies too, but isn't what was meant.
            match step {
                0 => field.click(),
                _ => {
                    field.type_text("$.items");
                    h.run();
                    h.event(egui::Event::Text("[*].id".into()));
                }
            }
            h.run();
        }
        shot(&mut h, "54-json-filter");
        assert_eq!(view(&h), ("[\n  1,\n  2\n]".into(), body.into()));
        // Raw and back: still filtered, still the server's bytes underneath.
        h.get_by_label("Raw").click();
        h.run();
        assert_eq!(view(&h), ("[\n  1,\n  2\n]".into(), body.into()));
        h.get_by_label("Pretty").click();
        h.run();
        assert_eq!(view(&h).0, "[\n  1,\n  2\n]");
        // An example is the response, not the view of it.
        h.get_by_label("Save as example").click();
        h.run();
        assert!(draft(&h).examples[0].body.contains("\"items\""));
        h.get_by_label("Show the whole body").click();
        h.run();
        assert!(view(&h).0.starts_with("{\n  \"items\""), "{}", view(&h).0);
        // Kept once typing was done (clicking Raw took the focus), not every prefix of it.
        let kept = vec!["$.items[*].id".to_owned()];
        assert_eq!(h.state().wb.ws.load_state().recent_filters, kept);
        h.get_by_label("Recent").click();
        h.run();
        shot(&mut h, "67-recent-filters");
        h.get_by_label("$.items[*].id").click();
        h.run();
        assert_eq!(view(&h).0, "[\n  1,\n  2\n]");
    }

    /// `{{?name}}` is asked for on Send, goes into that request only, and is offered again
    /// next time, without ever landing in an environment.
    #[test]
    fn prompt_variables_are_asked_for_on_send() {
        let mut h = with_request("prompt");
        let addr = crate::http::tests::echo_server();
        let draft = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        draft.url = format!("{addr}/{{{{?id}}}}");
        draft.headers = vec![KeyValue::new("X-Key", "{{ ?api key }}")];
        h.run();
        assert!(h.query_by_label_contains("Undefined").is_none());
        h.get_by_label("Send").click();
        h.run();
        let Some(Dialog::Prompt { values, .. }) = &mut h.state_mut().wb.dialog else {
            panic!("Send asks first");
        };
        let names: Vec<_> = values.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(names, ["?id", "?api key"]);
        values[0].1 = "7".into();
        values[1].1 = "k".into();
        h.run_steps(2);
        // The dialog's Send, drawn after the request's.
        h.get_all_by_label("Send").last().unwrap().click();
        wait(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        let shown = h.state().wb.response.as_ref().unwrap();
        let text = shown.result.as_ref().unwrap().text.to_lowercase();
        assert!(
            text.contains("/7 http/1.1") && text.contains("x-key: k"),
            "{text}"
        );
        assert!(!h.state().wb.vars.contains_key("?id"));

        h.get_by_label("Send").click();
        h.run();
        let Some(Dialog::Prompt { values, .. }) = &h.state().wb.dialog else {
            panic!("asked again: a new value may be wanted");
        };
        assert_eq!(values[0].1, "7", "the last answer is offered");
    }

    /// The schema snippet adds to what the user wrote, and what it adds passes on the
    /// response it came from.
    #[test]
    fn a_schema_test_is_added_from_the_response() {
        let mut h = with_request("schema-test");
        let body = r#"{"items":[{"id":1},{"id":2}],"next":null}"#;
        let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: headers.clone(),
                body: body.into(),
                truncated: false,
                sent: Default::default(),
                bytes: None,
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.state_mut().wb.open.as_mut().unwrap().draft.tests = "// mine".into();
        (h.state_mut().wb.req_tab, h.state_mut().wb.script_tab) =
            (ReqTab::Scripts, ScriptTab::Post);
        h.run();
        h.get_by_label("Snippets").click();
        h.run();
        h.get_by_label("Response matches its schema").click();
        h.run();
        let tests = draft(&h).tests.clone();
        assert!(tests.starts_with("// mine\n\npm.test("), "{tests}");

        let (empty, wire) = (
            HashMap::new(),
            crate::script::WireRequest {
                method: "GET".into(),
                url: String::new(),
                headers: Vec::new(),
                body: None,
            },
        );
        let out = crate::script::run(
            &tests,
            &crate::script::Input {
                name: "t",
                iteration: 0,
                iteration_count: 1,
                data: &empty,
                env: &empty,
                collection: &empty,
                globals: &empty,
                locals: &empty,
                request: &wire,
                response: Some(crate::script::ScriptResponse {
                    code: 200,
                    status: "OK",
                    time: 1,
                    headers: &headers,
                    body,
                }),
                cookie_url: "",
                jar: None,
                client: None,
            },
        );
        assert_eq!(out.error, None);
        assert!(
            out.tests.len() == 1 && out.tests[0].passed,
            "{:?}",
            out.tests
        );
    }

    #[test]
    fn the_authorization_code_grant_asks_for_where_to_sign_in() {
        let mut h = with_request("oauth-code");
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::OAuth2(Default::default());
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.run();
        assert!(h.query_by_label("Auth URL").is_none());
        h.get_by_label("Authorization code").click();
        h.run();
        shot(&mut h, "55-oauth-code");
        assert!(matches!(
            &draft(&h).auth,
            Auth::OAuth2(o) if o.grant == model::Grant::AuthorizationCode
        ));
        assert!(h.query_by_label("Auth URL").is_some());
        assert!(h.query_by_label("Redirect URI").is_some());
        assert!(h.query_by_label_contains("opens your browser").is_some());
    }

    /// Stacked, the request gets most of the height; the response folds to a bar that still
    /// says how the last Send went, stays folded after a restart, and ⌘J unfolds it.
    #[test]
    fn the_response_folds_to_a_bar_that_keeps_the_status() {
        let mut h = with_request("fold-response");
        h.state_mut().wb.side_by_side = false;
        h.state_mut().wb.open.as_mut().unwrap().draft.url = crate::http::tests::echo_server();
        h.run();
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| {
            app.wb.pending.is_empty() && app.wb.response.is_some()
        });
        h.run();
        let tabs = h.get_by_label("Timeline").rect();
        assert!(
            tabs.top() > 800.0 * 0.55,
            "the response starts at {}",
            tabs.top()
        );
        shot(&mut h, "response-stacked");
        button(&h, "Hide the response").click();
        h.run();
        shot(&mut h, "response-folded");
        assert!(h.query_by_label("Timeline").is_none(), "folded away");
        assert!(
            h.query_by_label_contains("200 OK").is_some(),
            "the status still shows"
        );
        assert!(
            h.state().wb.ws.load_state().hide_response,
            "and stays folded"
        );
        let key = KEYED_ACTIONS[5].0;
        h.key_press_modifiers(key.modifiers, key.logical_key);
        h.run();
        assert!(!h.state().wb.hide_response);
        assert!(h.query_by_label("Timeline").is_some());
    }

    /// GraphQL is a request type, not a body type; leaving it shows the query as the JSON
    /// that goes out, and coming back gives the query again.
    #[test]
    fn graphql_is_a_request_type_and_switching_keeps_the_query() {
        let mut h = with_request("gql-switch");
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "POST".into();
        h.run();
        assert!(h.query_by_label("Binary").is_some());
        assert!(
            h.query_by_label("GraphQL").is_none(),
            "no GraphQL body type"
        );
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GRAPHQL".into();
        h.run();
        let query = "{ me { id } }".to_owned();
        if let Body::GraphQL { query: q, .. } =
            &mut h.state_mut().wb.open.as_mut().unwrap().draft.body
        {
            *q = query.clone();
        }
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "POST".into();
        h.run();
        assert!(
            matches!(&draft(&h).body, Body::Json { text } if text.contains(r#""query": "{ me { id } }""#)),
            "{:?}",
            draft(&h).body
        );
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GRAPHQL".into();
        h.run();
        assert!(matches!(&draft(&h).body, Body::GraphQL { query: q, .. } if *q == query));
    }

    #[test]
    fn the_sidebar_folds_away_and_prod_can_be_painted_red() {
        let ws = workspace("env-color");
        ws.create_request(&ws.collections(), "r").unwrap();
        ws.save_env(Some("prod"), &[], &[]).unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.set_env(Some("prod".into()));
        h.run();
        button(&h, "Sidebar").click();
        h.run();
        assert!(
            h.query_by_label("New request").is_none(),
            "the tree is gone"
        );
        assert!(h.state().wb.ws.load_state().hide_sidebar, "and stays gone");
        button(&h, "Sidebar").click();
        h.run();
        h.get_by_label("Environment colour").click();
        h.run();
        h.get_by_label("● Red").click();
        h.run();
        shot(&mut h, "58-env-color");
        assert_eq!(h.state().env_color(), Some(RED));
        let kept = h.state().wb.ws.load_state().env_colors;
        assert_eq!(kept.get("prod"), Some(&[RED.r(), RED.g(), RED.b()]));
        // Other environments aren't painted.
        h.state_mut().wb.set_env(None);
        assert_eq!(h.state().env_color(), None);
        h.state_mut().wb.set_env(Some("prod".into()));
        h.run();
        h.get_by_label("Environment colour").click();
        h.run();
        h.get_by_label("None").click();
        h.run();
        assert_eq!(h.state().env_color(), None);
    }

    #[test]
    fn a_raw_body_says_its_type_and_xml_comes_out_indented() {
        let mut h = with_request("raw-xml");
        let text = "<a><b>1</b></a>".to_owned();
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Text { text };
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        // Named for what it changes.
        h.get_by_label("Content-Type");
        let content_type = |h: &Harness<'_, App>| {
            let headers = &draft(h).headers;
            let row = headers.iter().find(|r| r.key == "Content-Type");
            row.map(|r| r.value.clone())
        };
        let picker = |h: &Harness<'_, App>, value: &str| {
            (h.get_all_by_role(Role::ComboBox))
                .find(|n| n.accesskit_node().value().as_deref() == Some(value))
                .unwrap()
                .click();
        };
        picker(&h, "Text");
        h.run();
        h.get_by_label("XML").click();
        h.run();
        assert_eq!(content_type(&h).as_deref(), Some("application/xml"));
        h.get_by_label("Beautify").click();
        h.run();
        shot(&mut h, "59-raw-xml");
        let Body::Text { text } = &draft(&h).body else {
            panic!("not text")
        };
        assert_eq!(text, "<a>\n  <b>1</b>\n</a>");
        picker(&h, "XML");
        h.run();
        // The body mode row has a "Text" too; the list's comes last.
        h.get_all_by_label("Text").last().unwrap().click();
        h.run();
        assert_eq!(content_type(&h), None, "plain text needs no header");

        // An XML response reads indented; Raw is what came.
        let view: ResponseView = into_view(http::Response {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            elapsed: Duration::ZERO,
            headers: vec![("content-type".into(), "text/xml".into())],
            body: "<a><b>1</b></a>".into(),
            truncated: false,
            sent: Default::default(),
            bytes: None,
        });
        assert_eq!(
            (view.text.as_str(), view.raw()),
            ("<a>\n  <b>1</b>\n</a>", "<a><b>1</b></a>")
        );
        assert!(!view.json, "no JSON colours on XML");
    }

    #[test]
    fn the_tests_tab_narrows_to_failures() {
        let mut h = with_request("tests-filter");
        let test = |name: &str, passed| TestResult {
            name: name.into(),
            passed,
            error: (!passed).then(|| "expected 1 to equal 2".into()),
        };
        h.state_mut().wb.response = Some(Shown {
            result: Err("x".into()),
            tests: vec![
                test("status ok", true),
                test("has id", false),
                test("fast", true),
            ],
            logs: Vec::new(),
            past: None,
        });
        h.state_mut().wb.resp_tab = RespTab::Tests;
        h.run();
        assert!(h.query_by_label("status ok").is_some());
        h.get_by_label("Failed (1)").click();
        h.run();
        shot(&mut h, "56-tests-filter");
        assert!(h.query_by_label("status ok").is_none());
        assert!(h.query_by_label("has id").is_some());
        h.get_by_label("All (3)").click();
        h.run();
        assert!(h.query_by_label("fast").is_some());
    }

    #[test]
    fn the_breadcrumb_leads_to_the_folders_above() {
        let ws = workspace("crumbs");
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let users = ws.create_folder(&api, "users").unwrap();
        let get = ws.create_request(&users, "get user").unwrap();
        let mut h = harness(ws);
        h.state_mut().wb.activate(get, true);
        h.run();
        shot(&mut h, "57-breadcrumb");
        // The tree is folded, so this "users" is the breadcrumb's.
        h.get_by_label("users").click();
        h.run();
        assert_eq!(
            h.state().wb.folder_editor().map(|e| e.dir.clone()),
            Some(users)
        );
    }

    #[test]
    fn the_cookies_tab_lists_what_the_response_sets() {
        let mut h = with_request("resp-cookies");
        let cookie = |v: &str| ("set-cookie".to_owned(), v.to_owned());
        let head = |headers| http::Response {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            elapsed: Duration::ZERO,
            headers,
            body: String::new(),
            truncated: false,
            sent: http::Sent {
                url: "https://api.example.com/v1/users".into(),
                ..Default::default()
            },
            bytes: None,
        };
        let headers = vec![
            cookie("sid=abc; Max-Age=3600; HttpOnly"),
            ("content-type".into(), "text/plain".into()),
            cookie(
                "theme=dark; Domain=example.com; Path=/; Expires=Wed, 21 Oct 2037 07:28:00 GMT; \
                 Secure; SameSite=Lax",
            ),
            // Another site's: the jar turns it down, so it isn't listed as set.
            cookie("evil=1; Domain=other.org"),
        ];
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(head(headers))),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        h.get_by_label("Cookies (2)").click();
        h.run();
        shot(&mut h, "48-response-cookies");
        // As the jar keeps them: a missing Domain is the host and a missing Path the
        // URL's directory, so the cells aren't blank; both expiries are times.
        for cell in [
            "sid",
            "abc",
            "api.example.com",
            "/v1",
            "HttpOnly",
            "example.com",
            "2037-10-21 07:28 UTC",
            "Secure, SameSite=Lax",
        ] {
            assert!(h.query_by_label(cell).is_some(), "no {cell}");
        }
        assert_eq!(h.query_all_by_label_contains(" UTC").count(), 2);
        // No Set-Cookie, no tab: it doesn't stay stuck on an empty one.
        h.state_mut().wb.response.as_mut().unwrap().result = Ok(into_view(head(Vec::new())));
        h.run();
        assert!(h.query_by_label_contains("Cookies (").is_none());
        assert!(h.query_by_label("sid").is_none());
        assert!(
            h.query_by_label("Expires").is_none(),
            "back on the body, not an empty table"
        );
    }

    /// Settings > General > Response history off: a send still shows its response and the
    /// row's status, but none is kept to look back at, and the choice outlasts a restart.
    #[test]
    fn with_response_history_off_a_send_keeps_no_response() {
        let mut h = with_request("forget");
        h.state_mut().wb.settings = true;
        h.state_mut().wb.settings_tab = SettingsTab::General;
        h.run();
        h.get_by_label("Keep each request's last 10 responses")
            .click();
        h.run();
        h.state().wb.save_state();
        assert!(h.state().wb.ws.load_state().forget_responses);
        h.state_mut().wb.settings = false;
        h.state_mut().wb.open.as_mut().unwrap().draft.url = crate::http::tests::echo_server();
        h.run();
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        let path = h.state().wb.open.as_ref().unwrap().path.clone();
        assert_eq!(h.state().wb.statuses.get(&path), Some(&200));
        assert!(h.state().wb.ws.responses(&path).is_empty(), "nothing kept");
    }

    #[test]
    fn an_earlier_response_can_be_looked_back_at() {
        let mut h = with_request("past");
        let url = crate::http::tests::echo_server();
        let body = |app: &App| match app.wb.response.as_ref().map(|s| &s.result) {
            Some(Ok(view)) => view.text.to_lowercase(),
            _ => String::new(),
        };
        for path in ["first", "second"] {
            h.state_mut().wb.open.as_mut().unwrap().draft.url = format!("{url}/{path}");
            h.get_by_label("Send").click();
            wait(&mut h, |app| {
                body(app).starts_with(&format!("get /users/{path} "))
            });
        }
        h.get_by_label("History: just now").click();
        h.run();
        shot(&mut h, "46-response-history");
        // Each says how big it was, to tell a full page from an error at a glance.
        assert_eq!(h.get_all_by_label_contains(" B  ·  just now").count(), 2);
        // Newest first: the second entry is the first send.
        h.get_all_by_label_contains("200  ·  ")
            .nth(1)
            .unwrap()
            .click();
        h.run();
        assert!(
            body(h.state()).starts_with("get /users/first "),
            "{}",
            body(h.state())
        );
        // Kept on disk, so a restart still has them; Clear empties this request's list.
        let path = h.state().wb.open.as_ref().unwrap().path.clone();
        assert_eq!(h.state().wb.ws.responses(&path).len(), 2);
        // The tree row carries the last status, also after a restart.
        assert!(h.query_by_label("200").is_some());
        assert_eq!(h.state().wb.ws.last_statuses().get(&path), Some(&200));
        // × deletes one: the first send, the one on screen, which stays shown but is no
        // longer one History can bring back.
        h.get_by_label("History: just now").click();
        h.run();
        // The oldest row comes last.
        h.get_all_by_label("Delete this response")
            .last()
            .unwrap()
            .click();
        h.run();
        let left = h.state().wb.ws.responses(&path);
        assert_eq!(left.len(), 1);
        assert!(body(h.state()).starts_with("get /users/first "));
        assert_eq!(h.state().wb.response.as_ref().unwrap().past, None);
        // Now plain "History", after the sidebar tab of that name.
        h.get_all_by_label("History").last().unwrap().click();
        h.run();
        h.get_by_label("Clear response history").click();
        h.run();
        assert!(h.state().wb.ws.responses(&path).is_empty());
        assert!(h.query_by_label_contains("History: ").is_none());
        assert!(h.query_by_label("200").is_none(), "no status left to show");
    }

    #[test]
    fn saving_an_example_keeps_unsaved_edits_out_of_the_file() {
        let mut h = with_request("example");
        type_into(&mut h, 0, "http://x/unsaved");
        show_response(&mut h, "application/json", r#"{"id":1}"#.into());
        h.get_by_label("Save as example").click();
        h.run();
        let path = h.state().wb.open.as_ref().unwrap().path.clone();
        let on_disk = h.state().wb.ws.load_request(&path).unwrap();
        assert_eq!(on_disk.url, "", "the unsaved URL edit stays a draft");
        assert_eq!(
            on_disk.examples,
            [Example {
                name: "200 OK".into(),
                status: 200,
                content_type: "application/json".into(),
                body: "{\n  \"id\": 1\n}".into(),
            }]
        );
        let open = h.state().wb.open.as_ref().unwrap();
        assert!(open.dirty() && open.draft.examples.len() == 1);
        h.get_by_label("Examples (1)").click();
        (h.state_mut().wb.open.as_mut().unwrap().draft.examples).push(Example {
            name: "missing".into(),
            status: 404,
            ..Default::default()
        });
        h.run();
        // The status once: a name saved from a response already starts with it.
        assert!(h.query_by_label("200 · 200 OK").is_none());
        h.get_by_label("404 · missing");
    }

    /// There before any test is, as in Postman: hidden until one ran, it was never found.
    #[test]
    fn the_tests_tab_says_how_to_add_a_test() {
        let mut h = with_request("no-tests");
        show_response(&mut h, "text/plain", "ok".into());
        h.get_by_label("Tests").click();
        h.run();
        assert!(h.query_by_label_contains("No tests ran.").is_some());
    }

    #[test]
    fn find_in_response_counts_hits_and_scrolls_to_each() {
        let mut h = with_request("find");
        let body: String = (0..500)
            .map(|i| match i % 200 {
                7 => format!("NEEDLE {i}\n"),
                _ => "hay\n".into(),
            })
            .collect();
        show_response(&mut h, "text/plain", body);
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        h.event(egui::Event::Text("needle".into())); // case-insensitive
        h.run();
        h.get_by_label("1/3");
        h.key_press(Key::Enter);
        h.run();
        h.get_by_label("2/3");
        // Only rows on screen exist, so the second hit being there means we scrolled to it.
        assert!(h.query_by_label("NEEDLE 207").is_some());
        assert!(h.query_by_label("NEEDLE 7").is_none());
        h.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
        h.run();
        h.get_by_label("1/3");
        assert!(h.query_by_label("NEEDLE 7").is_some());

        // One letter in a big body: enough hits to step through, not millions of offsets.
        show_response(&mut h, "text/plain", "ab\n".repeat(2 * MAX_HITS));
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        h.event(egui::Event::Text("a".into()));
        h.run();
        h.get_by_label(&format!("1/{MAX_HITS}+"));
    }

    #[test]
    fn find_can_match_case_whole_words_or_a_pattern() {
        let mut h = with_request("find-options");
        let body = "NEEDLE 7\nneedles 42\nhay 7\n";
        show_response(&mut h, "text/plain", body.into());
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        let find = |h: &mut Harness<'_, App>, query: &str| {
            let shown = h.state_mut().wb.response.as_mut().unwrap();
            shown.result.as_mut().unwrap().find.query = query.into();
            h.run();
        };
        find(&mut h, "needle");
        h.get_by_label("1/2");
        h.get_by_label("Aa").click();
        h.run();
        h.get_by_label("1/1"); // only "needles"
        h.get_by_label("Aa").click();
        h.get_by_label("W").click();
        h.run();
        h.get_by_label("1/1"); // only "NEEDLE": "needles" goes on
        h.get_by_label("W").click();
        h.get_by_label(".*").click();
        find(&mut h, r"\d+");
        h.get_by_label("1/3");
        shot(&mut h, "66-find-pattern");
        // Matches of nothing would be thousands of invisible hits.
        find(&mut h, "z*");
        h.get_by_label("0/0");
        find(&mut h, "(");
        h.get_by_label("bad pattern");
        // As text, the same query is just a bracket.
        h.get_by_label(".*").click();
        h.run();
        h.get_by_label("0/0");

        // Esc in the field closes the row, and its highlights with it; the Find button
        // opens it again.
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::new("find")));
        h.run();
        h.key_press(Key::Escape);
        h.run();
        assert!(h.query_by_label("0/0").is_none() && h.query_by_label("Aa").is_none());
        let shown = h.state().wb.response.as_ref().unwrap();
        let find = &shown.result.as_ref().unwrap().find;
        assert!(
            find.query.is_empty() && find.hits.is_empty(),
            "nothing left marked"
        );
        h.get_by_label("Find").click();
        h.run();
        h.get_by_label("Aa");
        assert!(
            h.ctx.memory(|m| m.has_focus(egui::Id::new("find"))),
            "ready to type"
        );
    }

    #[test]
    fn a_folded_json_block_hides_its_lines_until_find_needs_them() {
        let mut h = with_request("fold");
        // Taller: stacked, the request keeps most of the window, and every line of this
        // body has to be on screen to be found.
        h.set_size(egui::vec2(1200.0, 1200.0));
        let long = "z".repeat(400);
        let body =
            format!(r#"{{"a":{{"x":"NEEDLE","y":2}},"w":"{long}","list":[1,2],"b":"tail"}}"#);
        show_response(&mut h, "application/json", body);
        let visible = |h: &Harness<'_, App>, line: &str| h.query_by_label(line).is_some();
        // Lines that open a block get an arrow: the body, "a" and "list".
        assert_eq!(h.get_all_by_label("Fold").count(), 3);
        h.get_all_by_label("Fold").nth(1).unwrap().click();
        h.run();
        shot(&mut h, "63-json-fold");
        assert!(!visible(&h, r#"    "x": "NEEDLE","#));
        assert!(!visible(&h, "  },"), "the closing line folds away too");
        assert!(visible(&h, "… }") && visible(&h, r#"  "list": ["#));
        h.get_by_label("Unfold").click();
        h.run();
        assert!(visible(&h, r#"    "x": "NEEDLE","#));

        // Wrapped, a fold hides rows rather than lines: "w" takes several rows, so the
        // rows of "list" aren't at its line numbers.
        h.get_by_label("Wrap").click();
        h.run();
        h.get_all_by_label("Fold").nth(2).unwrap().click();
        h.run();
        assert!(!visible(&h, "    1,"));
        assert!(visible(&h, r#"  "list": ["#) && visible(&h, r#"  "b": "tail""#));
        h.get_all_by_label("Fold").next().unwrap().click();
        h.run();
        assert!(!visible(&h, r#"  "b": "tail""#));
        // Find jumps to a hit inside a fold and opens just the folds around it.
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        h.event(egui::Event::Text("needle".into()));
        h.run();
        assert!(visible(&h, r#"    "x": "NEEDLE","#));
        assert_eq!(h.get_all_by_label("Unfold").count(), 1, "list stays folded");
    }

    #[test]
    fn pasting_a_curl_command_into_the_url_imports_it() {
        let mut h = with_request("curl");
        text_input(&h, 0).click();
        h.run();
        h.event(egui::Event::Paste(
            "curl 'https://api.test/x?a=1' \\\n  -H 'accept: text/plain' \\\n  --data-raw 'k=v'"
                .into(),
        ));
        h.run();
        let d = draft(&h);
        assert_eq!(
            (d.method.as_str(), d.url.as_str()),
            ("POST", "https://api.test/x?a=1")
        );
        assert_eq!(d.headers, [KeyValue::new("accept", "text/plain")]);
        assert_eq!(
            d.body,
            Body::Form {
                fields: vec![KeyValue::new("k", "v")]
            }
        );
    }

    #[test]
    fn url_query_and_params_table_stay_in_sync() {
        let mut h = with_request("params");
        type_into(&mut h, 0, "http://x/a?page=2&q=b");
        assert_eq!(
            draft(&h).params,
            [KeyValue::new("page", "2"), KeyValue::new("q", "b")]
        );
        // Inputs: URL, then key/value/description per row, then the blank row.
        type_into(&mut h, 7, "debug");
        assert_eq!(draft(&h).url, "http://x/a?page=2&q=b&debug");
        // A description documents the row; the URL has no place for it.
        type_into(&mut h, 3, "1-based");
        assert_eq!(draft(&h).params[0].description, "1-based");
        assert_eq!(draft(&h).url, "http://x/a?page=2&q=b&debug");
        // Unticking a row drops it from the URL but keeps it in the table. (The first real
        // box: the titles row has a hidden one to line up with the rows.)
        (h.get_all_by_role(Role::CheckBox))
            .find(|n| !n.accesskit_node().is_disabled())
            .unwrap()
            .click();
        h.run();
        shot(&mut h, "10-params-sync");
        assert_eq!(draft(&h).url, "http://x/a?q=b&debug");
        assert_eq!(draft(&h).params.len(), 3);
    }

    #[test]
    fn typing_double_braces_autocompletes_a_variable() {
        let mut h = with_request("complete");
        type_into(&mut h, 0, "{{ho");
        shot(&mut h, "11-autocomplete");
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(draft(&h).url, "{{host}}");
        // Enter picked the suggestion; it must not also have sent the request.
        assert!(h.state().wb.pending.is_empty());
        type_into(&mut h, 0, "/x");
        assert_eq!(draft(&h).url, "{{host}}/x", "cursor lands after the braces");
        shot(&mut h, "12-highlight");
    }

    /// 11-04: a click between U and R of `{{URL_Middleware}}` and a pick of URL_Member gave
    /// `{{URL_Member}}RL_Middleware}}`, and the list held only names starting with the text
    /// before the click: none but itself at the end of the name.
    #[test]
    fn a_variable_in_place_is_swapped_for_another_whole() {
        let ws = workspace("swap-var");
        ws.create_request(&ws.collections(), "r").unwrap();
        let vars = [
            KeyValue::new("URL_Middleware", "http://m"),
            KeyValue::new("URL_Member", "http://a"),
        ];
        ws.save_env(Some("dev"), &vars, &[]).unwrap();
        ws.save_state(&State {
            active_env: Some("dev".into()),
            ..Default::default()
        });
        let mut h = harness(ws);
        h.run();
        h.get_by_label("r").click();
        h.run();
        type_into(&mut h, 0, "{{URL_Middleware}}/x");
        for _ in 0..4 {
            h.key_press(Key::ArrowLeft);
        }
        h.run();
        assert!(
            h.query_by_label("URL_Member").is_some(),
            "at the end of the name, the others are offered too"
        );
        h.key_press(Key::Home);
        for _ in 0..3 {
            h.key_press(Key::ArrowRight);
        }
        h.run();
        // The list started on URL_Middleware, the one there; URL_Member sorts above it.
        h.key_press(Key::ArrowUp);
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(draft(&h).url, "{{URL_Member}}/x");
    }

    #[test]
    fn undefined_variable_is_defined_from_the_request_in_one_step() {
        let mut h = with_request("define");
        let tabs = |h: &Harness<'_, App>| h.get_by_label("Params").rect();
        let before = tabs(&h);
        type_into(&mut h, 0, "{{base}}/x");
        // Beside the tabs: the editor below stays where it was while `{{…}}` is typed.
        let warning = h.get_by_label("Undefined: base").rect();
        assert_eq!(tabs(&h), before);
        assert!(warning.top() < before.bottom() && warning.bottom() > before.top());
        // A pre-request script may set it: only warned of when nothing could.
        let script = "pm.variables.set('base', 'http://x')";
        h.state_mut().wb.open.as_mut().unwrap().draft.pre_request = script.into();
        h.run();
        assert!(h.query_by_label_contains("Undefined").is_none());
        h.state_mut()
            .wb
            .open
            .as_mut()
            .unwrap()
            .draft
            .pre_request
            .clear();
        h.run();
        h.get_by_label("Define in dev…").click();
        h.run();
        shot(&mut h, "20-define");
        // The editor opens with the missing name added and its value focused.
        let value = h
            .get_all_by_role(Role::TextInput)
            .find(|n| n.is_focused())
            .expect("value field focused");
        value.type_text("http://example.test");
        h.run();
        modal_save(&mut h);
        h.run();
        assert_eq!(h.state().wb.vars["base"], "http://example.test");
        assert_eq!(
            h.state().wb.active_env.as_deref(),
            Some("dev"),
            "editing keeps the env"
        );
        assert!(h.query_by_label_contains("Undefined").is_none());
    }

    #[test]
    fn globals_persist_and_appear_in_quick_look() {
        let mut h = with_request("globals");
        h.get_by_label("Globals").click();
        h.run();
        // The modal's fields come after the request editor's: shared key/value, then the
        // secret key; the secret value is masked, a password field.
        let inputs = h.get_all_by_role(Role::TextInput);
        let key = inputs
            .filter(|n| n.accesskit_node().placeholder() != Some(FILTER_HINT))
            .count()
            - 3;
        type_into(&mut h, key, "apiKey");
        type_into(&mut h, key + 1, "k-123");
        modal_save(&mut h);
        h.run();
        assert_eq!(h.state().wb.globals["apiKey"], "k-123");
        let reopened = Workspace::open(h.state().wb.ws.root.clone()).unwrap();
        assert_eq!(reopened.env_vars(None).unwrap()["apiKey"], "k-123");
        h.get_by_label("Quick look").click();
        h.run();
        shot(&mut h, "21-quick-look");
        assert!(var_field(&h, "k-123").is_some());
        assert!(
            var_field(&h, "127.0.0.1:1").is_some(),
            "env vars listed too"
        );
    }

    /// The Variables panel's field showing `value`.
    fn var_field<'h>(h: &'h Harness<'_, App>, value: &str) -> Option<egui_kittest::Node<'h>> {
        (h.get_all_by_role(Role::TextInput))
            .find(|n| n.accesskit_node().value().as_deref() == Some(value))
    }

    /// A value edited in the Variables panel is saved where it lives: an environment's
    /// shared value stays shared (it's what reaches git), a global shadowed by it is still
    /// listed, and Esc leaves a value as it was.
    #[test]
    fn a_variable_is_edited_where_it_lives_in_the_variables_panel() {
        let mut h = with_request("vars-panel");
        h.state()
            .wb
            .ws
            .set_var(None, "host", "global-host", false)
            .unwrap();
        h.state_mut().wb.reload_vars();
        h.get_by_label("Quick look").click();
        h.run();
        var_field(&h, "127.0.0.1:1").unwrap().click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        var_field(&h, "127.0.0.1:1")
            .unwrap()
            .type_text("10.0.0.2:80");
        h.run();
        h.key_press(Key::Enter);
        h.run();
        shot(&mut h, "21b-variables-panel");
        assert_eq!(h.state().wb.vars["host"], "10.0.0.2:80");
        let (shared, secret) = h.state().wb.ws.load_env(Some("dev")).unwrap();
        let host = |kv: &[KeyValue]| kv.iter().any(|v| v.key == "host");
        assert!(host(&shared) && !host(&secret), "{shared:?} {secret:?}");
        assert_eq!(
            h.get_all_by_label("host").count(),
            2,
            "the global stays listed under the environment's"
        );
        var_field(&h, "global-host").unwrap().click();
        h.run();
        var_field(&h, "global-host").unwrap().type_text("-typo");
        h.run();
        h.key_press(Key::Escape);
        h.run();
        assert_eq!(h.state().wb.globals["host"], "global-host");
        assert!(var_field(&h, "global-host").is_some(), "shown as it was");
    }

    /// The request the test brokers in `mqtt::tests` expect, with its will through a
    /// variable.
    fn mqtt_request(name: &str, port: u16) -> Harness<'static, App> {
        let mut h = with_request(name);
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "MQTT".into();
        d.url = format!("mqtt://127.0.0.1:{port}");
        d.auth = Auth::Basic {
            username: "u".into(),
            password: "p".into(),
        };
        d.mqtt.will_topic = "status/{{device}}".into();
        d.mqtt.will_payload = "offline".into();
        (d.mqtt.will_qos, d.mqtt.will_retain) = (1, true);
        let topic = |filter: &str| model::Topic {
            filter: filter.into(),
            ..Default::default()
        };
        d.mqtt.topics = vec![topic("a/#"), topic("denied")];
        h.state_mut()
            .wb
            .vars
            .insert("device".into(), "tester".into());
        h
    }

    fn got(app: &App, text: &str) -> bool {
        let events = app.wb.stream.as_ref().unwrap().events();
        (events.iter()).any(|(_, e)| matches!(e, Event::In(t) if t == text))
    }

    /// Socket.IO has a Settings tab of its own: the path typed and the v2 picked there
    /// reach a 2.x server mounted elsewhere (it drops clients that don't ping), and v2
    /// says a JSON body won't go as auth.
    #[test]
    fn socketio_settings_reach_a_v2_server_mounted_elsewhere() {
        let (addr, server) = crate::stream::tests::socketio_v2_server("/chat");
        let mut h = with_request("sio-v2");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        (d.method, d.url) = ("SOCKETIO".into(), format!("http://{addr}/chat"));
        h.run();
        h.get_by_label("Settings").click();
        h.run();
        fn path<'h>(h: &'h Harness<'_, App>) -> egui_kittest::Node<'h> {
            let mut fields = h.get_all_by_role(Role::TextInput);
            (fields.find(|n| n.accesskit_node().placeholder() == Some("/socket.io/"))).unwrap()
        }
        path(&h).click();
        h.run();
        path(&h).type_text("/rt");
        h.run();
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("v3, v4");
        h.get(picker).click();
        h.run();
        h.get_by_label("v2").click();
        h.run();
        let want = model::SocketIo {
            path: "/rt".into(),
            v2: true,
        };
        assert_eq!(draft(&h).socketio, want);
        shot(&mut h, "68-socketio-settings");
        // Where the payload is typed, it says v2 sends none.
        h.get_by_label("Auth payload").click();
        h.run();
        assert!(h.query_by_label_contains("no auth payload").is_some());
        // The box is there before Connect, so a message can be ready; Send waits.
        assert!(h.get_by_label("Send").accesskit_node().is_disabled());
        h.get_by_label("Connect").click();
        wait_live(&mut h, |app| got(app, r#"welcome {"n":1}"#));
        // Not an event: refused beside the box, and the connection goes on.
        h.state_mut().wb.compose.text = "[1, 2]".into();
        h.get_by_label("Send").click();
        h.run_steps(2);
        assert!(
            h.state().wb.compose.error.contains("event name"),
            "{}",
            h.state().wb.compose.error
        );
        // Under the box, where the eye is: the status bar is far away.
        assert!(h.query_by_label_contains("event name").is_some());
        assert!(!h.state().wb.status.contains("event name"));
        assert!(h.state().wb.stream.as_ref().unwrap().live);
        // The event named in its own field, its argument in the box; Ack asks for an answer.
        let hint = Some("chat; empty: the message names it");
        for step in 0..2 {
            let field = (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == hint)
                .unwrap();
            match step {
                0 => field.click(),
                _ => field.type_text("say"),
            }
            h.run();
        }
        h.get_by_label("Ack").click();
        h.state_mut().wb.compose.text = r#"{"text": "hi"}"#.into();
        h.run();
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            (events.iter()).any(|(_, e)| matches!(e, Event::Out(_)))
        });
        h.get_by_label("Disconnect").click();
        h.run();
        let (pings, sent) = server.join().unwrap();
        assert!(pings >= 2, "{pings} pings");
        let say = r#"42/chat,1["say",{"text":"hi"}]"#;
        assert_eq!(sent, ["40/chat,", say, "41/chat,", ""]);
    }

    /// Every kind of request has a Settings tab with what its client uses: WebSocket, SSE
    /// and gRPC had none, so a self-signed server or a slow call couldn't be dealt with,
    /// and rows a kind ignores would only mislead.
    #[test]
    fn every_kind_of_request_has_the_settings_its_client_uses() {
        let mut h = with_request("kinds");
        const ROWS: [&str; 18] = [
            "HTTP version",
            "Follow original HTTP method",
            "Verify TLS certificate",
            "Cookie jar",
            "Timeout",
            "Handshake timeout",
            "Connect timeout",
            "Response timeout",
            "Deadline",
            "Reconnection attempts",
            "Disabled TLS versions",
            "Maximum message size",
            "Include default values",
            "TLS server name",
            "Import paths",
            "Client ID",
            "Handshake path",
            "Credentials file",
        ];
        for (method, want) in [
            (
                "GET",
                vec![
                    "HTTP version",
                    "Follow original HTTP method",
                    "Verify TLS certificate",
                    "Cookie jar",
                    "Timeout",
                    "Disabled TLS versions",
                ],
            ),
            (
                "SSE",
                vec![
                    "HTTP version",
                    "Verify TLS certificate",
                    "Cookie jar",
                    "Response timeout",
                    "Reconnection attempts",
                    "Disabled TLS versions",
                ],
            ),
            (
                "WS",
                vec![
                    "Verify TLS certificate",
                    "Cookie jar",
                    "Handshake timeout",
                    "Reconnection attempts",
                    "Disabled TLS versions",
                    "Maximum message size",
                ],
            ),
            (
                "SOCKETIO",
                vec![
                    "Verify TLS certificate",
                    "Cookie jar",
                    "Handshake timeout",
                    "Reconnection attempts",
                    "Disabled TLS versions",
                    "Maximum message size",
                    "Handshake path",
                ],
            ),
            (
                "GRPC",
                vec![
                    "Verify TLS certificate",
                    "Deadline",
                    "Disabled TLS versions",
                    "Maximum message size",
                    "Include default values",
                    "TLS server name",
                    "Import paths",
                ],
            ),
            (
                "MQTT",
                vec![
                    "Verify TLS certificate",
                    "Connect timeout",
                    "Reconnection attempts",
                    "Maximum message size",
                    "Client ID",
                ],
            ),
            // MQTT's connection rows less the message size, which a NATS server sets.
            (
                "NATS",
                vec![
                    "Verify TLS certificate",
                    "Connect timeout",
                    "Reconnection attempts",
                    "Credentials file",
                ],
            ),
        ] {
            h.state_mut().wb.open.as_mut().unwrap().draft.method = method.into();
            h.run();
            h.get_by_label("Settings").click();
            h.run();
            // A checkbox row is named twice: its label, and the box named after it.
            let shown: Vec<_> = (ROWS.into_iter())
                .filter(|l| h.query_all_by_label(l).next().is_some())
                .collect();
            assert_eq!(shown, want, "{method}");
        }
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GRPC".into();
        h.run();
        // Import paths are typed a folder a line: Enter starts the next one.
        h.get_by_role(Role::MultilineTextInput).click();
        h.run();
        h.get_by_role(Role::MultilineTextInput)
            .type_text("../shared\nprotos");
        h.run();
        let settings = &draft(&h).settings;
        assert_eq!(settings.import_paths, ["../shared", "protos"]);
        shot(&mut h, "98-grpc-settings");
    }

    /// Topics subscribe on Connect, Send publishes where the request says, and a topic
    /// that can't be published to is refused before it reaches the broker.
    #[test]
    fn mqtt_subscribes_publishes_and_disconnects() {
        let mut h = mqtt_request("mqtt", crate::mqtt::tests::broker());
        h.run();
        assert!(h.query_by_label("Params").is_none(), "MQTT has no query");
        // Only the will is set, and the tab says so.
        h.get_by_label("Settings").click();
        h.run();
        h.state_mut().wb.open.as_mut().unwrap().draft.mqtt.client_id = "tester".into();
        h.run();
        shot(&mut h, "65-mqtt-settings");
        h.get_by_label("Topics (2)").click();
        h.run();
        h.get_by_label("Connect").click();
        wait_live(&mut h, |app| got(app, "[a/1] hello"));
        // Connected and quiet, it draws a frame a second for its clock: its spinner drew
        // one after another for as long as the connection lasted, all CPU under WARP.
        // Without the timer that writes unsaved edits 2 s after a click: it asks for a
        // frame when it is due, and a step that comes 1.25 to 1.5 s after the click is
        // told less than 500 ms (what was asked, less the harness's 250 ms step). A
        // runner slow to connect got there: 308 ms on macOS CI, 369 ms here after a
        // sleep of 750 ms.
        h.state_mut().wb.drafts_due = None;
        h.step();
        let delay = h.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(delay >= Duration::from_millis(500), "{delay:?}");

        h.state_mut().wb.compose.text = "ping".into();
        for (topic, why) in [("", "needs a topic"), ("cmd/#", "subscribing")] {
            h.state_mut().wb.open.as_mut().unwrap().draft.mqtt.topic = topic.into();
            h.get_by_label("Send").click();
            h.run_steps(2);
            assert!(
                h.state().wb.compose.error.contains(why),
                "{}",
                h.state().wb.compose.error
            );
        }
        // 3.1.1 has nowhere to put them; dropping them silently would mislead.
        let m = &mut h.state_mut().wb.open.as_mut().unwrap().draft.mqtt;
        (m.topic, m.user_properties) = ("cmd".into(), vec![KeyValue::new("unit", "C")]);
        h.get_by_label("Send").click();
        h.run_steps(2);
        assert!(
            h.state().wb.compose.error.contains("MQTT 5"),
            "{}",
            h.state().wb.compose.error
        );
        let m = &mut h.state_mut().wb.open.as_mut().unwrap().draft.mqtt;
        (m.user_properties[0].enabled, m.expiry_secs) = (false, 60);
        h.state_mut().wb.compose.error.clear();
        h.get_by_label("Send").click();
        h.run_steps(2);
        assert!(
            h.state().wb.compose.error.contains("MQTT 5"),
            "{}",
            h.state().wb.compose.error
        );
        h.state_mut()
            .wb
            .open
            .as_mut()
            .unwrap()
            .draft
            .mqtt
            .expiry_secs = 0;
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| got(app, "[a/echo] echo cmd ping"));
        shot(&mut h, "33-mqtt");

        // Unticking a topic while connected unsubscribes it then and there.
        let ticks: Vec<_> = h.get_all_by_role(Role::CheckBox).collect();
        assert_eq!(
            ticks[1].accesskit_node().toggled(),
            Some(egui::accesskit::Toggled::True)
        );
        ticks[1].click();
        wait_live(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            (events.iter()).any(|(_, e)| *e == Event::Info("unsubscribed: denied".into()))
        });

        h.get_by_label("Disconnect").click();
        // Not `!live`: that flips on the click, before the session has said how it ended,
        // and a slow runner (CI's macOS) then sees the events without the close.
        wait(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            matches!(events.last(), Some((_, Event::Closed(_))))
        });
        let events = h.state().wb.stream.as_ref().unwrap().events();
        let (_, last) = events.last().unwrap();
        assert_eq!(*last, Event::Closed("disconnected".into()), "{events:?}");
    }

    /// What the Mac's menu bar hands a frame for a picked item is taken as the shortcut
    /// it names: the sidebar goes and comes back, a new request is asked for.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_menu_bar_pick_acts_as_its_shortcut() {
        let mut h = with_request("menu-bar");
        assert!(!h.state().wb.hide_sidebar);
        for hidden in [true, false] {
            h.event(crate::menu::pressed(&KEYED_ACTIONS[2].0));
            h.run();
            assert_eq!(h.state().wb.hide_sidebar, hidden);
        }
        let tabs = h.state().wb.tabs.len();
        h.event(crate::menu::pressed(&NEW_REQUEST));
        h.run();
        assert!(h.state().wb.tabs.len() > tabs || h.state().wb.dialog.is_some());
    }

    /// On a Mac the content runs under the title bar: the sidebar starts below the
    /// traffic lights, and with it hidden the tabs start to their right, or the first
    /// tab would be under the close button.
    #[test]
    fn the_merged_title_bar_keeps_clear_of_the_traffic_lights() {
        use crate::appearance::{TITLE_BAR, TRAFFIC_LIGHTS};
        let mut h = with_request("title-bar");
        let top = |h: &Harness<'_, App>| h.get_by_label("Environment").rect().top();
        assert!(top(&h) < TITLE_BAR, "elsewhere the window has its own bar");
        h.state_mut().in_title_bar = true;
        h.run();
        assert!(top(&h) >= TITLE_BAR, "{}", top(&h));
        shot(&mut h, "69-title-bar");
        h.state_mut().wb.hide_sidebar = true;
        h.run();
        // The topmost "r" is the tab; the request's name below it is another.
        let tab = (h.get_all_by_label("r").map(|n| n.rect()))
            .min_by(|a, b| a.top().total_cmp(&b.top()))
            .unwrap();
        let left = tab.left();
        assert!(left >= TRAFFIC_LIGHTS, "{left}");
        shot(&mut h, "70-title-bar-no-sidebar");
    }

    /// NATS end to end in the window: its own tabs, subjects subscribed on Connect, a
    /// publish refused beside the box until it names one subject, headers and variables
    /// sent with it, a request answered, and a subject unticked while connected.
    #[test]
    fn nats_subscribes_publishes_asks_and_disconnects() {
        let mut h = with_request("nats");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "NATS".into();
        d.url = format!("nats://127.0.0.1:{}", crate::nats::tests::server());
        let subject = |subject: &str| model::NatsSubject {
            subject: subject.into(),
            ..Default::default()
        };
        d.nats.subjects = vec![subject("orders.>"), subject("audit")];
        d.headers = vec![KeyValue::new("Trace", "{{host}}")];
        h.run();
        assert!(h.query_by_label("Params").is_none(), "NATS has no query");
        assert!(
            h.query_by_label("Scripts").is_none(),
            "nothing runs scripts"
        );
        h.get_by_label("Subjects (2)").click();
        h.run();
        h.get_by_label("Connect").click();
        wait_live(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            (events.iter()).any(|(_, e)| *e == Event::Info("subscribed: audit".into()))
        });

        h.state_mut().wb.compose.text = "ping".into();
        for (subject, why) in [("", "needs a subject"), ("orders.*", "subscribing")] {
            h.state_mut().wb.open.as_mut().unwrap().draft.nats.subject = subject.into();
            h.get_by_label("Send").click();
            h.run_steps(2);
            assert!(
                h.state().wb.compose.error.contains(why),
                "{}",
                h.state().wb.compose.error
            );
        }
        h.state_mut().wb.open.as_mut().unwrap().draft.nats.subject = "orders.new".into();
        h.get_by_label("Send").click();
        // The header's variable is filled in; it comes back on orders.>.
        wait_live(&mut h, |app| {
            got(app, "[orders.new · Trace=127.0.0.1:1] ping")
        });
        shot(&mut h, "66-nats");

        let n = &mut h.state_mut().wb.open.as_mut().unwrap().draft.nats;
        (n.subject, n.send) = ("svc.echo".into(), model::NatsSend::Request);
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| {
            got(app, "[reply to svc.echo · Trace=127.0.0.1:1] ping")
        });

        // Unticking a subject while connected unsubscribes it then and there.
        let ticks: Vec<_> = h.get_all_by_role(Role::CheckBox).collect();
        ticks[1].click();
        wait_live(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            (events.iter()).any(|(_, e)| *e == Event::Info("unsubscribed: audit".into()))
        });

        h.get_by_label("Disconnect").click();
        wait(&mut h, |app| {
            let events = app.wb.stream.as_ref().unwrap().events();
            matches!(events.last(), Some((_, Event::Closed(_))))
        });
        let events = h.state().wb.stream.as_ref().unwrap().events();
        let (_, last) = events.last().unwrap();
        assert_eq!(*last, Event::Closed("disconnected".into()), "{events:?}");
    }

    /// JetStream and a key-value bucket in the window, against a real server: a row
    /// naming a stream reads it, a JetStream publish says where it was stored, the
    /// streams are listed, and the Key-value tab puts a value and gets it back.
    #[test]
    fn nats_reads_a_stream_and_a_bucket() {
        let server = crate::nats::tests::real(&[("ORDERS", "orders.>")], &["config"]);
        let mut h = with_request("nats-js");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "NATS".into();
        d.url = format!("nats://127.0.0.1:{}", server.port);
        d.nats.subjects = vec![model::NatsSubject {
            subject: "orders.>".into(),
            stream: "ORDERS".into(),
            ..Default::default()
        }];
        (d.nats.subject, d.nats.send) = ("orders.new".into(), model::NatsSend::JetStream);
        h.run();
        h.get_by_label("Subjects (1)").click();
        h.run();
        // Nothing to ask of a server that isn't connected.
        assert!(
            h.get_by_label("List streams")
                .accesskit_node()
                .is_disabled()
        );
        h.get_by_label("Connect").click();
        let said = |app: &App, start: &str| {
            let events = app.wb.stream.as_ref().unwrap().events();
            (events.iter()).any(|(_, e)| matches!(e, Event::Info(s) if s.starts_with(start)))
        };
        wait_live(&mut h, |app| {
            said(app, "subscribed: orders.> in ORDERS (new)")
        });
        h.state_mut().wb.compose.text = "ping".into();
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| got(app, "[orders.new · ORDERS #1] ping"));
        assert!(said(h.state(), "orders.new: stored in ORDERS as #1"));
        h.get_by_label("List streams").click();
        wait_live(&mut h, |app| said(app, "stream ORDERS: orders.>"));
        shot(&mut h, "67-nats-jetstream");

        h.get_by_label("Key-value").click();
        h.run();
        // No bucket named yet.
        assert!(h.get_by_label("Keys").accesskit_node().is_disabled());
        let n = &mut h.state_mut().wb.open.as_mut().unwrap().draft.nats;
        (n.bucket, n.key, n.value) = ("config".into(), "mode".into(), "{{host}}".into());
        h.run();
        h.get_by_label("Put").click();
        wait_live(&mut h, |app| said(app, "kv config: put mode, revision 1"));
        h.get_by_label("Get").click();
        // The value's variable was filled in.
        wait_live(&mut h, |app| {
            got(app, "[kv config · mode · rev 1] 127.0.0.1:1")
        });
        shot(&mut h, "68-nats-kv");
    }

    /// MQTT 5 properties go out with each publish, variables filled in; the broker
    /// echoes them back.
    #[test]
    fn mqtt_5_publishes_user_properties() {
        let mut h = mqtt_request("mqtt5", crate::mqtt::tests::broker_v5());
        let m = &mut h.state_mut().wb.open.as_mut().unwrap().draft.mqtt;
        (m.client_id, m.v5, m.topic) = ("tester".into(), true, "cmd".into());
        let mut off = KeyValue::new("off", "x");
        off.enabled = false;
        m.user_properties = vec![KeyValue::new("from", "{{device}}"), off];
        (m.content_type, m.response_topic) = ("text/plain".into(), "reply/{{device}}".into());
        m.expiry_secs = 60;
        // The fake broker checks the will carries these.
        (m.will_content_type, m.will_expiry_secs) = ("text/plain".into(), 300);
        h.run();
        h.get_by_label("Properties (4)").click();
        h.run();
        h.get_by_label("Connect").click();
        wait_live(&mut h, |app| got(app, "[a/1] hello"));
        h.state_mut().wb.compose.text = "ping".into();
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| {
            let tags = "content-type=text/plain · response-topic=reply/tester · expiry=60s";
            got(
                app,
                &format!("[a/echo · {tags} · from=tester] echo cmd ping"),
            )
        });
        shot(&mut h, "67-mqtt-properties");
        h.get_by_label("Disconnect").click();
        wait(&mut h, |app| !app.wb.stream.as_ref().unwrap().live);
    }

    #[test]
    fn grpc_streams_connect_take_messages_and_end() {
        let mut h = with_request("grpc-stream");
        let (proto, url) = crate::grpc::tests::greeter();
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        (d.method, d.url, d.proto) = ("GRPC".into(), url, proto);
        d.rpc = "greet.v1.Greeter/Hello".into();
        d.body = Body::Json {
            text: r#"{"name": "ada"}"#.into(),
        };
        h.run();
        assert!(
            h.query_by_label("Connect").is_none(),
            "a unary method sends"
        );
        h.state_mut().wb.open.as_mut().unwrap().draft.rpc = "greet.v1.Greeter/Chat".into();
        h.run();
        h.get_by_label("Connect").click();
        let replies = |app: &App| {
            let s = app.wb.stream.as_ref().unwrap();
            s.events()
                .iter()
                .filter(|(_, e)| matches!(e, Event::In(_)))
                .count()
        };
        wait_live(&mut h, |app| replies(app) == 1);

        // A typo is refused before it reaches the wire; the call goes on.
        h.state_mut().wb.compose.text = r#"{"nmae": "bob"}"#.into();
        h.get_by_label("Send").click();
        h.run_steps(2);
        assert!(
            h.state().wb.compose.error.contains("nmae"),
            "{}",
            h.state().wb.compose.error
        );
        h.state_mut().wb.compose.text = r#"{"name": "bob"}"#.into();
        h.get_by_label("Send").click();
        wait_live(&mut h, |app| replies(app) == 2);
        shot(&mut h, "32-grpc-stream");

        // Half-close: the server finishes its side and the call ends cleanly.
        h.get_by_label("End stream").click();
        wait(&mut h, |app| !app.wb.stream.as_ref().unwrap().live);
        let events: Vec<_> = h
            .state()
            .wb
            .stream
            .as_ref()
            .unwrap()
            .events()
            .iter()
            .map(|(_, e)| e.clone())
            .collect();
        assert_eq!(
            events,
            [
                Event::Open("calling greet.v1.Greeter/Chat".into()),
                Event::Out(r#"{"name":"ada"}"#.into()),
                Event::In(r#"{"message":"hi ada x0"}"#.into()),
                Event::Out(r#"{"name": "bob"}"#.into()),
                Event::In(r#"{"message":"hi bob x0"}"#.into()),
                Event::Closed("OK".into()),
            ]
        );
    }

    #[test]
    fn graphql_fields_complete_while_typing() {
        let mut h = with_request("gql-complete");
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("GET");
        h.get(picker).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        let schema = crate::graphql::parse(&crate::graphql::tests::sample());
        h.state_mut().wb.explorer.schema = Some(schema);
        h.run();
        let query = |h: &Harness<'_, App>| match &draft(h).body {
            Body::GraphQL { query, .. } => query.clone(),
            _ => panic!("not GraphQL"),
        };
        // The first multiline field: the query, above the variables.
        fn editor<'h>(h: &'h Harness<'_, App>) -> egui_kittest::Node<'h> {
            h.get_all_by_role(Role::MultilineTextInput).next().unwrap()
        }
        editor(&h).click();
        h.run();
        editor(&h).type_text("{ us");
        h.run();
        shot(&mut h, "95-graphql-complete");
        let item = egui_kittest::kittest::By::new().label("users");
        assert!(h.query(item).is_some(), "users is offered");
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(query(&h), "{ users");
        editor(&h).type_text(" { na");
        h.run();
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(query(&h), "{ users { name");
        // Typed out, Enter is a new line again.
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(query(&h), "{ users { name\n");
    }

    /// A document of several operations runs only the named one: the picker shows which,
    /// and only then, since a lone operation needs no name.
    #[test]
    fn the_operation_to_run_is_picked_when_the_query_holds_several() {
        let mut h = with_request("gql-operation");
        let combo = |v: &'static str| {
            egui_kittest::kittest::By::new()
                .role(Role::ComboBox)
                .value(v)
        };
        h.get(combo("GET")).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        fn set(h: &mut Harness<'_, App>, text: &str) {
            if let Body::GraphQL { query, .. } =
                &mut h.state_mut().wb.open.as_mut().unwrap().draft.body
            {
                *query = text.into();
            }
            h.run();
        }
        set(&mut h, "query A { a }");
        assert!(
            h.query(combo("A")).is_none(),
            "one operation needs no picker"
        );
        set(&mut h, "query A { a }\nmutation B { b }");
        let o = h.state_mut().wb.open.as_mut().unwrap();
        o.saved = o.draft.clone();
        h.get(combo("A")).click();
        h.run();
        h.get_by_label("B").click();
        h.run();
        assert_eq!(draft(&h).operation, "B");
        assert!(h.query(combo("B")).is_some());
        // An edit like any other, saved with the request.
        assert!(h.state().wb.open.as_ref().unwrap().dirty());
    }

    /// A one-line query (pasted from devtools) is laid out on a click, and the editor
    /// reaches down to the variables instead of stopping at 8 rows above empty space.
    #[test]
    fn a_graphql_query_is_beautified_and_reaches_the_divider() {
        let mut h = with_request("gql-beautify");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "GRAPHQL".into();
        d.body = Body::GraphQL {
            query: "{ a { b } }".into(),
            variables: String::new(),
        };
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        h.get_by_label("Beautify").click();
        h.run();
        let Body::GraphQL { query, .. } = &draft(&h).body else {
            panic!("not GraphQL")
        };
        assert_eq!(query, "{\n  a {\n    b\n  }\n}");
        let editor = h.get_by_role(Role::MultilineTextInput).rect();
        let variables = h.get_by_label("Variables").rect();
        let gap = variables.top() - editor.bottom();
        assert!(gap < 36.0, "{gap}: {editor:?} {variables:?}");
    }

    /// A .proto path has room to be read, more in a wider pane; its hint is a path, the
    /// note beside it says what empty does.
    #[test]
    fn the_proto_path_has_room() {
        let mut h = with_request("proto-room");
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GRPC".into();
        h.run();
        let field = (h.get_all_by_role(Role::TextInput))
            .find(|n| n.accesskit_node().placeholder() == Some("protos/service.proto"))
            .unwrap();
        assert!(field.rect().width() > 280.0, "{:?}", field.rect());
    }

    /// Subscriptions are browsed like queries: a field under their root is written as a
    /// subscription, which then connects instead of posting.
    #[test]
    fn the_explorer_writes_a_subscription_from_its_own_root() {
        let mut h = with_request("gql-subscription");
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("GET");
        h.get(picker).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        let scalar = |name| serde_json::json!({ "kind": "SCALAR", "name": name, "ofType": null });
        let json = serde_json::json!({ "data": { "__schema": {
            "queryType": { "name": "Query" },
            "subscriptionType": { "name": "Subscription" },
            "types": [
                { "kind": "OBJECT", "name": "Query", "fields": [
                    { "name": "version", "args": [], "type": scalar("String") }
                ]},
                { "kind": "OBJECT", "name": "Subscription", "fields": [
                    { "name": "ticks", "args": [], "type": scalar("Int") }
                ]}
            ]
        }}});
        h.state_mut().wb.explorer.schema = Some(crate::graphql::parse(&json.to_string()));
        h.run();
        h.get_by_label("ticks: Int").click_accesskit();
        h.run();
        let Body::GraphQL { query, .. } = &draft(&h).body else {
            panic!("body changed type")
        };
        assert!(query.starts_with("subscription Ticks {"), "{query}");
    }

    /// Postman and Bruno take argument values in fields, not as hand-written JSON: each
    /// declared variable gets a row taking its type's values, written into the JSON.
    #[test]
    fn graphql_variables_fill_in_as_a_form() {
        let mut h = with_request("gql-vars");
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("GET");
        h.get(picker).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        h.state_mut().wb.explorer.schema =
            Some(crate::graphql::parse(&crate::graphql::tests::sample()));
        if let Body::GraphQL { query, .. } = &mut h.state_mut().wb.open.as_mut().unwrap().draft.body
        {
            *query = "query Q($id: ID!, $first: Int = 10, $role: Role, $input: UserInput, \
                $on: Boolean) { user(id: $id) { id } }"
                .into();
        }
        h.run();
        let variables = |h: &Harness<'_, App>| match &draft(h).body {
            Body::GraphQL { variables, .. } => variables.clone(),
            _ => panic!("not GraphQL"),
        };
        // The field, or picker, on a variable's row.
        fn on_row<'h>(h: &'h Harness<'_, App>, label: &str, role: Role) -> egui_kittest::Node<'h> {
            let y = h.get_by_label(label).rect().center().y;
            (h.get_all_by_role(role))
                .find(|n| (n.rect().center().y - y).abs() < 6.0)
                .unwrap_or_else(|| panic!("no {role:?} beside {label}"))
        }
        on_row(&h, "$id ID!", Role::TextInput).click();
        h.run();
        on_row(&h, "$id ID!", Role::TextInput).type_text("u1");
        h.run();
        assert_eq!(variables(&h), "{\n  \"id\": \"u1\"\n}");
        // A number goes in unquoted, a variable too, so it arrives a number; the default
        // shows until then.
        let first = on_row(&h, "$first Int", Role::TextInput);
        assert_eq!(first.accesskit_node().placeholder(), Some("10 (default)"));
        first.click();
        h.run();
        on_row(&h, "$first Int", Role::TextInput).type_text("{{n}}");
        h.run();
        // Below the fold of the short stacked pane, so not by pointer.
        on_row(&h, "$role Role", Role::ComboBox).click_accesskit();
        h.run();
        h.get_by_label("ADMIN").click();
        h.run();
        on_row(&h, "$on Boolean", Role::ComboBox).click_accesskit();
        h.run();
        h.get_by_label("true").click();
        h.run();
        // An input object lists every field of its type before it has a value, as
        // Postman's does: ticked ones are sent.
        let ticked = |h: &Harness<'_, App>, label: &str| {
            let node = h.get_all_by_label(label).next().unwrap();
            node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
        };
        for field in ["name String!", "email String", "friend UserInput"] {
            assert!(!ticked(&h, field), "{field}");
        }
        // Filled in from the schema with random values of their types (an email for
        // `email`): what it requires and its scalars. The input inside stays unticked and
        // closed, or a type that holds itself would go on forever.
        h.get_by_label("Fill in its fields").click_accesskit();
        h.run();
        let input = |h: &Harness<'_, App>| -> serde_json::Value {
            let members = crate::graphql::members(&variables(h)).unwrap();
            let raw = &members.iter().find(|m| m.0 == "input").unwrap().1;
            serde_json::from_str(raw).unwrap()
        };
        let filled = input(&h);
        assert!(
            filled["name"].as_str().is_some_and(|n| !n.is_empty()),
            "{filled}"
        );
        assert!(
            filled["email"].as_str().is_some_and(|e| e.contains('@')),
            "{filled}"
        );
        assert!(filled.get("friend").is_none(), "{filled}");
        assert!(ticked(&h, "name String!") && !ticked(&h, "friend UserInput"));
        assert!(h.query_by_label("Fill in its fields").is_none(), "filled");
        // Cleared, a ticked field is still sent, empty: unticking is what leaves it out.
        on_row(&h, "name String!", Role::TextInput).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.key_press(Key::Backspace);
        h.run();
        assert_eq!(input(&h)["name"], "", "{}", input(&h));
        // Ticked, the input inside fills in and lists its own fields; unticked, a field
        // goes out of the value. The rest of the JSON stays as typed.
        h.get_by_label("friend UserInput").click_accesskit();
        h.run();
        assert!(input(&h)["friend"]["name"].is_string(), "{}", input(&h));
        assert_eq!(h.get_all_by_label("name String!").count(), 2);
        h.get_all_by_label("email String")
            .next()
            .unwrap()
            .click_accesskit();
        h.run();
        assert!(input(&h).get("email").is_none(), "{}", input(&h));
        assert!(
            variables(&h).contains("\"first\": {{n}},"),
            "{}",
            variables(&h)
        );
        // Side by side, the whole form shows.
        h.set_size(egui::vec2(1600.0, 900.0));
        h.run();
        shot(&mut h, "74-graphql-variables-form");
        h.set_size(egui::vec2(1200.0, 800.0));
        h.run();
        // Fill in values off: a field ticked starts empty, and that's kept.
        h.get_by_label("Fill in values").click_accesskit();
        h.run();
        h.get_all_by_label("email String")
            .next()
            .unwrap()
            .click_accesskit();
        h.run();
        assert_eq!(input(&h)["email"], "");
        assert!(h.state().wb.ws.load_state().gql_blank);
        // Emptied, a variable is left out.
        on_row(&h, "$id ID!", Role::TextInput).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.key_press(Key::Backspace);
        h.run();
        assert!(!variables(&h).contains("\"id\""), "{}", variables(&h));
        // One the query doesn't declare can be removed.
        if let Body::GraphQL { variables, .. } =
            &mut h.state_mut().wb.open.as_mut().unwrap().draft.body
        {
            *variables = "{\"old\": 1, \"first\": 2}".into();
        }
        h.run();
        h.get_by_label("$old not in the query");
        h.get_by_label("Remove").click_accesskit();
        h.run();
        assert_eq!(variables(&h), "{\n  \"first\": 2\n}");
        // The JSON stays a click away.
        h.get_by_label("JSON").click();
        h.run();
        assert!(h.state().wb.explorer.vars_json);
        h.get_all_by_role(Role::MultilineTextInput).nth(1).unwrap();
    }

    /// However long the query, its variables stay in the window: they used to sit under
    /// it, and a long query took scrolling to the end to reach them.
    #[test]
    fn graphql_variables_stay_in_view_under_a_long_query() {
        let mut h = with_request("gql-long");
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("GET");
        h.get(picker).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        let fields: Vec<String> = (0..300).map(|i| format!("  field{i}")).collect();
        if let Body::GraphQL { query, .. } = &mut h.state_mut().wb.open.as_mut().unwrap().draft.body
        {
            *query = format!("query {{\n{}\n}}", fields.join("\n"));
        }
        h.run();
        h.get_by_label("JSON").click();
        h.run();
        shot(&mut h, "74b-graphql-long-query");
        let window = h.ctx.content_rect();
        let variables = h.get_all_by_role(Role::MultilineTextInput).nth(1).unwrap();
        assert!(
            window.contains_rect(variables.rect()),
            "{:?} outside {window:?}",
            variables.rect()
        );
    }

    #[test]
    fn graphql_schema_explorer_writes_the_query() {
        let mut h = with_request("gql");
        // The method picker, not the method badge on the tab.
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("GET");
        h.get(picker).click();
        h.run();
        h.get_by_label("GraphQL").click();
        h.run();
        assert!(matches!(draft(&h).body, Body::GraphQL { .. }));
        assert!(
            h.query_by_label("Body").is_none(),
            "the Body tab reads Query"
        );
        let url = crate::http::tests::json_server(crate::graphql::tests::sample());
        type_into(&mut h, 0, &url);
        h.get_by_label("Fetch schema").click();
        wait(&mut h, |app| !app.wb.explorer.loading);
        // A field's ▸ opens the fields of what it returns, and theirs in turn.
        let open = |h: &mut Harness<'_, App>, label: &str| {
            let line = h.get_all_by_label(label).last().unwrap().rect();
            let toggle = line.left_center() - egui::vec2(9.0, 0.0);
            h.drag_at(toggle);
            h.drop_at(toggle);
            h.run();
        };
        assert!(h.query_by_label("role: Role").is_none());
        open(&mut h, "users(first: Int): [User!]!");
        open(&mut h, "role: Role");
        h.get_by_label("ADMIN");
        shot(&mut h, "30-graphql-schema");
        // Every type is there to look at, inputs and enums too. Below the fold of the
        // short pane, so not by pointer.
        h.get_by_label("Types (3)").click_accesskit();
        h.run();
        h.get_by_label("input UserInput").click_accesskit();
        h.run();
        h.get_by_label("name: String!");
        h.get_by_label("user(id: ID!): User").click_accesskit();
        h.run();
        shot(&mut h, "31-graphql-inserted");
        let Body::GraphQL { query, variables } = &draft(&h).body else {
            panic!("body changed type")
        };
        assert!(query.starts_with("query User($id: ID!) {"), "{query}");
        // A new variable comes with a random value of its type, to send as it is.
        let value = |text: &str, name: &str| {
            let members = crate::graphql::members(text).unwrap();
            members.into_iter().find(|m| m.0 == name).unwrap().1
        };
        let id = value(variables, "id");
        assert_eq!(id.len(), 38, "a quoted UUID: {id}");
        // Further down, a click adds just that field's path to the query, its root's
        // argument declared; an enum's value isn't a field to add.
        h.get_by_label("role: Role").click_accesskit();
        h.run();
        h.get_by_label("ADMIN").click_accesskit();
        h.run();
        shot(&mut h, "73-graphql-path-added");
        let Body::GraphQL { query, variables } = &draft(&h).body else {
            panic!("body changed type")
        };
        assert!(
            query.starts_with("query User($id: ID!, $first: Int) {"),
            "{query}"
        );
        assert!(
            query.ends_with("  users(first: $first) {\n    role\n  }\n}\n"),
            "{query}"
        );
        // Only the new one: what the earlier one holds is the user's by now.
        assert_eq!(value(variables, "id"), id);
        assert!(
            value(variables, "first").parse::<u64>().is_ok(),
            "{variables}"
        );

        // Another root field joins the query too: one query asks for several.
        h.get_by_label("version: String").click_accesskit();
        h.run();
        let query = |h: &Harness<'_, App>| match &draft(h).body {
            Body::GraphQL { query, .. } => query.clone(),
            _ => panic!("body changed type"),
        };
        let both = query(&h);
        assert!(
            both.contains("  user(id: $id) {") && both.ends_with("  }\n  version\n}\n"),
            "{both}"
        );
        // Unticked, a root field starts it over, and that's kept.
        h.get_by_label("Add to the query").click();
        h.run();
        h.get_by_label("version: String").click_accesskit();
        h.run();
        assert_eq!(query(&h), "query Version {\n  version\n}\n");
        assert!(h.state().wb.ws.load_state().gql_replace);
    }

    /// The request editor has its own Save; the modal's is drawn last.
    #[test]
    fn edits_made_while_away_show_up_when_the_window_regains_focus() {
        let mut h = with_request("refocus");
        let path = h.state().wb.open.as_ref().unwrap().path.clone();
        // What an MCP client or a git pull does while the user is in another window.
        let external = |h: &Harness<'_, App>, url: &str| {
            let ws = &h.state().wb.ws;
            let req = Request {
                url: url.into(),
                ..Default::default()
            };
            ws.save_request(&path, &req).unwrap();
            ws.save_env(Some("dev"), &[KeyValue::new("host", url)], &[])
                .unwrap();
            ws.create_request(&ws.collections(), url.trim_start_matches("http://"))
                .unwrap();
        };
        external(&h, "http://first");
        h.event(egui::Event::WindowFocused(true));
        h.run();
        assert_eq!(draft(&h).url, "http://first");
        assert_eq!(h.state().wb.vars["host"], "http://first");
        h.get_by_label("first");

        // Unsaved typing must survive; the user is told instead.
        type_into(&mut h, 0, "/mine");
        external(&h, "http://second");
        h.event(egui::Event::WindowFocused(true));
        h.run();
        assert_eq!(draft(&h).url, "http://first/mine");
        assert!(h.state().wb.status.contains("changed on disk"));
        h.get_by_label("second");
    }

    fn modal_save(h: &mut Harness<'_, App>) {
        h.get_all_by_label("Save").last().unwrap().click();
        h.run();
    }

    fn wait(h: &mut Harness<'_, App>, done: impl Fn(&App) -> bool) {
        wait_live(h, done);
        h.run();
    }

    /// The response toolbar: Raw shows the body as received and Pretty brings the
    /// indented one back; Wrap is kept across restarts; Save… writes what the server
    /// sent to the path given, Enter confirming.
    /// A word double-clicked in the response body is what its right-click menu stores, here
    /// as a new shared global; the clipboard, which egui's label selection only hands its
    /// text to, is left alone.
    #[test]
    fn a_response_selection_is_set_as_a_variable() {
        let mut h = with_request("resp-set-var");
        show_response(&mut h, "application/json", r#"{"token":"abc123"}"#.into());
        let copies = |h: &Harness<'_, App>| {
            (h.output().platform_output.commands.iter())
                .filter(|c| matches!(c, egui::OutputCommand::CopyText(_)))
                .count()
        };
        // Press and release in frames of their own, as by hand.
        let click = |h: &mut Harness<'_, App>, pos: egui::Pos2, button: egui::PointerButton| {
            h.hover_at(pos);
            for pressed in [true, false] {
                let modifiers = Modifiers::NONE;
                h.event(egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                });
                h.run();
                assert_eq!(copies(h), 0, "nothing copied");
            }
        };
        let by = egui_kittest::kittest::By::new();
        let line = (h.get(by.clone().role(Role::Label).label_contains("abc123")))
            .rect()
            .left_center();
        // `x(c)`: before the char `c` of `  "token": "abc123"`; `at` is over its `c`.
        let font = egui::TextStyle::Monospace.resolve(&h.ctx.global_style());
        let char_w = h.ctx.fonts_mut(|f| f.glyph_width(&font, '0'));
        let x = |c: f32| line + egui::vec2(char_w * c, 0.0);
        let at = x(14.5);
        let menu_text = |h: &Harness<'_, App>| {
            let id = egui::Id::new("label-menu-text");
            h.ctx.data(|d| d.get_temp::<Option<String>>(id)).flatten()
        };

        // A click selects nothing (egui would still copy the whole line).
        click(&mut h, at, egui::PointerButton::Secondary);
        assert_eq!(menu_text(&h), None);
        h.get_by_label("Select text to set it as a variable");
        h.key_press(Key::Escape);
        h.run();
        click(&mut h, at, egui::PointerButton::Primary);
        click(&mut h, at, egui::PointerButton::Secondary);
        assert_eq!(menu_text(&h), None, "a click selects nothing");
        h.key_press(Key::Escape);
        h.run();
        // Dragged across `abc123`, from the cursor before it to the one after.
        let press = |h: &mut Harness<'_, App>, pos: egui::Pos2, pressed: bool| {
            let (button, modifiers) = (egui::PointerButton::Primary, Modifiers::NONE);
            h.event(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            });
            h.run();
        };
        let select = |h: &mut Harness<'_, App>| {
            h.hover_at(x(12.0));
            press(h, x(12.0), true);
            h.hover_at(x(15.0));
            h.run();
            h.hover_at(x(18.0));
            h.run();
            press(h, x(18.0), false);
            h.run();
        };
        select(&mut h);
        assert_eq!(copies(&h), 0, "the selection's text isn't copied");
        click(&mut h, at, egui::PointerButton::Secondary);
        shot(&mut h, "94-response-selection-menu");
        assert_eq!(menu_text(&h).as_deref(), Some("abc123"));
        // Copy, as any text menu has. The menu's, not the response bar's icon of the same name.
        let copy = h
            .get_all(by.clone().role(Role::Button).label("Copy"))
            .last();
        let copy = copy.unwrap().rect().center();
        h.hover_at(copy);
        let mut copied = Vec::new();
        for pressed in [true, false] {
            let (button, modifiers) = (egui::PointerButton::Primary, Modifiers::NONE);
            h.event(egui::Event::PointerButton {
                pos: copy,
                button,
                pressed,
                modifiers,
            });
            h.step();
            copied.extend(
                (h.output().platform_output.commands.iter()).filter_map(|c| match c {
                    egui::OutputCommand::CopyText(text) => Some(text.clone()),
                    _ => None,
                }),
            );
        }
        h.run();
        assert_eq!(copied, ["abc123"]);
        select(&mut h);
        click(&mut h, at, egui::PointerButton::Secondary);
        for label in ["Set as variable in Globals", "New variable…"] {
            let at = h
                .get(by.clone().role(Role::Button).label_contains(label))
                .rect()
                .center();
            click(&mut h, at, egui::PointerButton::Primary);
        }
        assert!(matches!(
            &h.state().wb.dialog,
            Some(Dialog::Name { kind: NameKind::NewVar { env: None, value, secret: true }, .. })
                if value == "abc123"
        ));
        h.get_by_label("Secret").click();
        h.run();
        h.event(egui::Event::Text("token".into()));
        h.run();
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none(), "{}", h.state().wb.status);
        let (shared, secret) = h.state().wb.ws.load_env(None).unwrap();
        assert_eq!(
            shared,
            [KeyValue::new("token", "abc123")],
            "unticked: shared"
        );
        assert!(secret.is_empty());
    }

    #[test]
    fn response_body_switches_wraps_and_saves() {
        let mut h = with_request("resp-tools");
        let raw = r#"{"a":[1,2],"b":"x"}"#;
        show_response(&mut h, "application/json", raw.into());
        let text = |h: &Harness<'_, App>| {
            let shown = h.state().wb.response.as_ref().unwrap();
            shown.result.as_ref().unwrap().text.clone()
        };
        assert!(text(&h).starts_with("{\n  \"a\": ["), "{}", text(&h));
        h.get_by_label("Raw").click();
        h.run();
        assert_eq!(text(&h), raw);
        h.get_by_label("Pretty").click();
        h.run();
        assert!(text(&h).starts_with("{\n"));

        let look = r#"{"id":42,"name":"中文名稱","tags":["a","b"],"ok":true,"none":null,"price":-1.5e3,"note":"a long value that runs well past the width of the pane so that wrapping has something to do, again and again and again and again and again and again and again"}"#;
        show_response(&mut h, "application/json", look.into());
        shot(&mut h, "40-response-pretty");
        h.get_by_label("Wrap").click();
        h.run();
        assert!(h.state().wb.wrap_response);
        h.get_by_label("Raw").click();
        h.run();
        shot(&mut h, "41-response-raw-wrapped");
        show_response(&mut h, "application/json", raw.into());
        let ws = h.state().wb.ws.clone();
        assert!(ws.load_state().wrap_response, "kept for the next start");

        h.get_by_label("Save…").click();
        h.run();
        let file = ws.root.join("body.json");
        let Some(Dialog::SaveBody { path, .. }) = &mut h.state_mut().wb.dialog else {
            panic!("the save dialog should be open");
        };
        assert!(path.ends_with("r.json"), "named after the request: {path}");
        *path = file.display().to_string();
        h.key_press(Key::Enter);
        h.run();
        assert!(h.state().wb.dialog.is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw, "as received");
    }

    #[test]
    fn an_xml_body_is_filtered_by_xpath() {
        let mut h = with_request("xpath");
        let xml = r#"<list><item id="a"><n>1</n></item><item id="b"><n>2</n></item></list>"#;
        show_response(&mut h, "application/xml", xml.into());
        let hints: Vec<_> = (h.get_all_by_role(Role::TextInput))
            .filter_map(|n| n.accesskit_node().placeholder().map(str::to_owned))
            .collect();
        assert!(
            hints.contains(&"Filter: //item/@id".to_owned()),
            "{hints:?}"
        );
        // Right under Find, above the line: both narrow the body, so they sit together.
        h.key_press_modifiers(Modifiers::COMMAND, Key::F);
        h.run();
        let field = |h: &Harness<'_, App>, hint| {
            (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == Some(hint))
                .map(|n| n.rect())
        };
        let (find, filter) = (
            field(&h, "Find").unwrap(),
            field(&h, "Filter: //item/@id").unwrap(),
        );
        assert!(filter.top() - find.bottom() < 8.0, "{find:?} {filter:?}");
        // Only over the body it filters.
        h.get_by_label("Headers (1)").click();
        h.run();
        assert!(field(&h, "Filter: //item/@id").is_none());
        let view = h
            .state_mut()
            .wb
            .response
            .as_mut()
            .unwrap()
            .result
            .as_mut()
            .unwrap();
        view.filter = "//item[@id='b']".into();
        view.apply_filter();
        assert_eq!(view.text, "<item id=\"b\">\n  <n>2</n>\n</item>");
        assert_eq!(view.raw(), xml, "Save still writes the whole body");
        view.filter = "//item[".into();
        view.apply_filter();
        assert!(
            view.filter_error.contains("isn't closed"),
            "{}",
            view.filter_error
        );
    }

    #[test]
    fn a_huge_body_waits_to_be_shown_but_saves_at_once() {
        let mut h = with_request("huge");
        let body = format!(r#"{{"blob": "{}"}}"#, "x".repeat(LARGE_BODY));
        show_response(&mut h, "application/json", body.clone());
        shot(&mut h, "70-huge-body");
        assert!(h.query_by_label_contains("This body is 5.0 MB").is_some());
        for gone in ["Pretty", "Wrap", "Find"] {
            assert!(
                h.query_by_label(gone).is_none(),
                "{gone} waits for the body"
            );
        }
        let filter = |h: &Harness<'_, App>| {
            (h.get_all_by_role(Role::TextInput))
                .any(|n| n.accesskit_node().placeholder() == Some("Filter: $.items[*].id"))
        };
        assert!(!filter(&h), "nor a filter to run over all of it");
        h.get_by_label("Save to file…").click();
        h.run();
        assert!(matches!(h.state().wb.dialog, Some(Dialog::SaveBody { .. })));
        h.state_mut().wb.dialog = None;
        h.get_by_label("Show anyway").click();
        h.run();
        assert!(h.query_by_label("Pretty").is_some());
        assert!(filter(&h));
        let view = h
            .state()
            .wb
            .response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert!(view.pretty && view.text.starts_with("{\n"));
        assert_eq!(view.raw(), body);

        // A type chosen to show raw stays raw once shown; a small body isn't held.
        let head = |body: String| http::Response {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            elapsed: Duration::ZERO,
            headers: vec![("content-type".into(), "application/json".into())],
            body,
            truncated: false,
            sent: Default::default(),
            bytes: None,
        };
        let mut view: ResponseView = shown_view(head(body), &["application/json".into()]);
        assert_eq!(view.held, Some(true));
        view.reveal();
        assert!(!view.pretty && view.other.is_some());
        assert_eq!(into_view::<()>(head("{}".into())).held, None);
    }

    /// An image response shows as one, and Save… writes the very bytes that came: read as
    /// text, they'd be mangled for good.
    #[test]
    fn an_image_response_is_previewed_and_saved_byte_for_byte() {
        let mut h = with_request("image");
        let img = image::RgbaImage::from_fn(120, 80, |x, y| {
            image::Rgba([(x * 2) as u8, (y * 3) as u8, 160, 255])
        });
        let mut png = Vec::new();
        (img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)).unwrap();
        let show = |h: &mut Harness<'_, App>, bytes: Vec<u8>| {
            h.state_mut().wb.response = Some(Shown {
                result: Ok(into_view(http::Response {
                    status: 200,
                    reason: "OK".into(),
                    version: "HTTP/1.1".into(),
                    elapsed: Duration::ZERO,
                    headers: vec![("content-type".into(), "image/png".into())],
                    body: String::new(),
                    bytes: Some(bytes),
                    truncated: false,
                    sent: Default::default(),
                })),
                tests: Vec::new(),
                logs: Vec::new(),
                past: None,
            });
            h.run();
        };
        show(&mut h, png.clone());
        shot(&mut h, "64-image-preview");
        h.get_by_label("120 × 80");
        h.get_by_label(&human_size(png.len())); // the bar's size is the bytes'
        // The text tools have no text to work on.
        for gone in ["Copy", "Save as example", "Wrap"] {
            assert!(h.query_by_label(gone).is_none(), "{gone}");
        }
        h.get_by_label("Save…").click();
        h.run();
        let file = h.state().wb.ws.root.join("body.png");
        let Some(Dialog::SaveBody { path, .. }) = &mut h.state_mut().wb.dialog else {
            panic!("the save dialog should be open");
        };
        assert!(path.ends_with("r.png"), "named for its type: {path}");
        *path = file.display().to_string();
        h.key_press(Key::Enter);
        h.run();
        assert_eq!(std::fs::read(&file).unwrap(), png);

        let mut webp = Vec::new();
        (img.write_to(
            &mut std::io::Cursor::new(&mut webp),
            image::ImageFormat::WebP,
        ))
        .unwrap();
        show(&mut h, webp);
        h.get_by_label("120 × 80");

        let mut gif = Vec::new();
        (img.write_to(&mut std::io::Cursor::new(&mut gif), image::ImageFormat::Gif)).unwrap();
        show(&mut h, gif);
        h.get_by_label("120 × 80");

        // Not a picture it reads: its size, and a button to keep it.
        show(&mut h, b"PK\x03\x04\xff\xff".to_vec());
        assert!(h.query_by_label_contains("6 B of binary data").is_some());
        assert!(h.query_by_label("Open in browser").is_none());
        assert!(h.state().wb.dialog.is_none());
        h.get_by_label("Save to file…").click();
        h.run();
        assert!(matches!(h.state().wb.dialog, Some(Dialog::SaveBody { .. })));
    }

    /// What this pane can't draw goes to the browser (or PDF viewer) with the bytes that
    /// came: a PDF read as text would be mangled. Save… names a PDF for its type too.
    #[test]
    fn html_pdf_and_svg_open_outside_with_their_own_extension() {
        let head = |content_type: &str| http::Response {
            status: 200,
            reason: "OK".into(),
            version: "HTTP/1.1".into(),
            elapsed: Duration::ZERO,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: String::new(),
            bytes: None,
            truncated: false,
            sent: Default::default(),
        };
        assert_eq!(
            external_type(&head("text/html; charset=utf-8")),
            Some("html")
        );
        assert_eq!(external_type(&head("application/pdf")), Some("pdf"));
        assert_eq!(external_type(&head("image/svg+xml")), Some("svg"));
        assert_eq!(external_type(&head("application/json")), None);

        let mut h = with_request("report");
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                bytes: Some(b"%PDF-1.7\n\xe2\xe3\xcf\xd3".to_vec()),
                ..head("application/pdf")
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        h.get_by_label("Open in browser");
        h.get_by_label("Save…").click();
        h.run();
        let Some(Dialog::SaveBody { path, .. }) = &h.state().wb.dialog else {
            panic!("the save dialog should be open");
        };
        assert!(path.ends_with(".pdf"), "{path}");
    }

    /// An SVG is drawn sharp on a HiDPI screen (pixels per point times its size), yet no
    /// bigger than the GPU takes; the size shown is the SVG's own.
    #[test]
    fn an_svg_is_drawn_at_the_screens_scale_within_the_gpus_limit() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80">
            <rect width="120" height="80" fill="#ff0000"/></svg>"##;
        let (pixels, size) = svg_pixels(svg, 2.0, 8192).unwrap();
        assert_eq!((pixels.size, size), ([240, 160], [120, 80]));
        assert_eq!(pixels.pixels[160 * 240 / 2 + 120], egui::Color32::RED);
        let (pixels, _) = svg_pixels(svg, 2.0, 60).unwrap();
        assert_eq!(pixels.size, [60, 40]);
        assert!(svg_pixels("<svg", 1.0, 8192).is_err());
    }

    /// An SVG response opens drawn, as Postman's Preview; Raw and Pretty show its XML
    /// with the text tools, and Preview comes back to the picture.
    #[test]
    fn an_svg_response_opens_as_a_picture_and_switches_to_its_text() {
        let mut h = with_request("logo");
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="10" height="10"/></svg>"#;
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), "image/svg+xml".into())],
                body: svg.into(),
                bytes: None,
                truncated: false,
                sent: Default::default(),
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        shot(&mut h, "65-svg-preview");
        h.get_by_label("120 × 80");
        for gone in ["Wrap", "Find"] {
            assert!(h.query_by_label(gone).is_none(), "{gone}");
        }
        h.get_by_label("Raw").click();
        h.run();
        assert!(h.query_by_label("120 × 80").is_none());
        assert!(h.query_by_label_contains("<rect").is_some());
        h.get_by_label("Find");
        h.get_by_label("Preview").click();
        h.run();
        h.get_by_label("120 × 80");
    }

    /// A PDF of `pages` 200 × 100 pt pages, each filled with its colour ("r g b").
    fn pdf_of(pages: &[&str]) -> Vec<u8> {
        let n = pages.len();
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
        ];
        for (i, rgb) in pages.iter().enumerate() {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents {} 0 R >>",
                4 + 2 * i
            ));
            let content = format!("{rgb} rg 0 0 200 100 re f");
            objects.push(format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ));
        }
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            pdf.extend(format!("{o:010} 00000 n \n").bytes());
        }
        let trailer = format!("trailer\n<< /Size {} /Root 1 0 R >>\n", objects.len() + 1);
        pdf.extend(format!("{trailer}startxref\n{xref}\n%%EOF\n").bytes());
        pdf
    }

    /// A PDF page is drawn sharp at the screen's scale, sized in points; what isn't a PDF
    /// hayro can read is an error, never a crash: the bytes are the server's.
    #[test]
    fn a_pdf_page_is_drawn_and_a_broken_one_is_an_error() {
        let pdf = pdf_of(&["1 0 0", "0 0 1"]);
        let (pixels, size, pages) = pdf_pixels(&pdf, 1, 2.0, 8192).unwrap();
        assert_eq!((pixels.size, size, pages), ([400, 200], [200, 100], 2));
        assert_eq!(pixels.pixels[200 * 400 / 2 + 200], egui::Color32::BLUE);
        let (pixels, ..) = pdf_pixels(&pdf, 0, 2.0, 100).unwrap();
        assert_eq!(pixels.size, [100, 50]);
        assert_eq!(pixels.pixels[25 * 100 + 50], egui::Color32::RED);
        assert!(pdf_pixels(b"%PDF-1.4 garbage", 0, 1.0, 8192).is_err());
    }

    /// A PDF response shows its first page, and the arrows turn the pages.
    #[test]
    fn a_pdf_response_is_previewed_page_by_page() {
        let mut h = with_request("pages");
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), "application/pdf".into())],
                body: String::new(),
                bytes: Some(pdf_of(&["1 0 0", "0 0 1", "0 1 0"])),
                truncated: false,
                sent: Default::default(),
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        h.run();
        shot(&mut h, "66-pdf-preview");
        h.get_by_label("200 × 100");
        h.get_by_label("Page 1 of 3");
        h.get_by_label("Next page").click();
        h.run();
        h.get_by_label("Page 2 of 3");
        h.get_by_label("Previous page").click();
        h.run();
        h.get_by_label("Page 1 of 3");
    }

    /// A small file can claim a huge picture: decoding one would take more RAM than a VDI
    /// has. This PNG of zeros is a few KB, and 70 MB decoded.
    #[test]
    fn an_image_too_big_to_decode_is_refused() {
        let img = image::GrayImage::new(8400, 8400);
        let mut png = Vec::new();
        (img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)).unwrap();
        let ctx = egui::Context::default();
        let err = decode_image(&ctx, &png).err().unwrap();
        assert!(err.contains("limit"), "{err}");
    }

    /// Ten background tabs of big responses would be more than the VDI has free: a big
    /// one isn't kept, and coming back says why it's gone. A small one is kept.
    #[test]
    fn background_tabs_keep_only_small_responses() {
        let mut h = with_request("parked");
        let ws = h.state().wb.ws.clone();
        let s = ws.create_request(&ws.collections(), "s").unwrap();
        let r = h.state().wb.open.as_ref().unwrap().path.clone();
        h.state_mut().wb.reload();
        // Pinned: a preview tab would be reused for `s` rather than parked.
        h.state_mut().wb.activate(r.clone(), true);
        for (size, kept) in [(MAX_PARKED_RESPONSE + 1, false), (100, true)] {
            show_response(&mut h, "text/plain", "x".repeat(size));
            h.state_mut().wb.activate(s.clone(), true);
            h.state_mut().wb.activate(r.clone(), true);
            h.run();
            assert_eq!(h.state().wb.response.is_some(), kept, "{size} bytes");
            assert_eq!(h.state().wb.status.contains("wasn't kept"), !kept);
            h.state_mut().wb.status.clear();
        }
    }

    /// Ctrl+S, Ctrl+Enter and Ctrl+N also match with Shift held: the Shift ones must come
    /// first, or Save as would save over the request and Send and download would send.
    /// An MCP client operates the window through `apitool-cli mcp --window` (`relay`): it
    /// sees and edits what's open, picks the environment and presses Send, and what the
    /// workspace tools change shows at once. Only this machine's programs holding the
    /// token get in, and never a web page.
    #[test]
    fn an_mcp_client_operates_the_window() {
        use serde_json::{Value, json};
        let ws = workspace("mcp-window");
        let mut h = harness(ws.clone());
        h.state_mut().wb.mcp_window = true;
        h.step();
        let state = ws.load_state();
        assert!(
            state.mcp_addr.starts_with("127.0.0.1:") && state.mcp_token.len() == 48,
            "{:?}",
            state.mcp_addr
        );

        let host = crate::http::tests::echo_server().replace("/users", "");
        let call = |id: u64, name: &str, args: Value| {
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": name, "arguments": args } })
        };
        let messages = [
            json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": { "name": "t", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            call(
                2,
                "save_request",
                json!({ "path": "users/list",
                "request": { "method": "GET", "url": "{{host}}/users" } }),
            ),
            call(
                3,
                "set_variables",
                json!({ "environment": "dev", "variables": { "host": host } }),
            ),
            call(4, "select_environment", json!({ "environment": "dev" })),
            call(
                5,
                "open_request",
                json!({ "path": "users/list", "request": {
                "method": "GET", "url": "{{host}}/users",
                "headers": [{ "key": "X-Edit", "value": "unsaved" }] } }),
            ),
            call(6, "send_in_window", json!({})),
            call(7, "get_window", json!({})),
            call(8, "select_environment", json!({ "environment": "nope" })),
        ];
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let relay_ws = ws.clone();
        let client = std::thread::spawn(move || {
            let mut out = Vec::new();
            apitool_core::mcp::relay(&relay_ws, input.as_bytes(), &mut out).unwrap();
            String::from_utf8(out).unwrap()
        });
        // The window answers on its frames.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !client.is_finished() {
            assert!(Instant::now() < deadline, "the client still waits");
            h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        let replies: Vec<Value> = (client.join().unwrap().lines())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let text = |i: usize| -> Value {
            let r = &replies[i]["result"];
            assert_ne!(r["isError"], true, "{r}");
            serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        assert_eq!(replies.len(), 9, "the notification gets no answer");
        let instructions = replies[0]["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("inside the open apitool window"),
            "{instructions}"
        );
        let tools = replies[1]["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "send_in_window"));

        // What was saved shows in the tree without the window losing focus first.
        let shown = |n: &Node| matches!(n, Node::Folder { children, .. } if !children.is_empty());
        assert!(h.state().wb.tree.iter().any(shown), "the tree reloaded");
        assert_eq!(text(4)["environment"], "dev");
        assert_eq!(text(5)["unsaved"], true);
        // The inline request left its name out: still "list", not renamed to nothing.
        assert_eq!(h.state().wb.open.as_ref().unwrap().draft.name, "list");

        // Send went out as the window has it: unsaved header, environment's host.
        let sent = text(6);
        assert_eq!(sent["response"]["status"], 200, "{sent}");
        let wire = sent["response"]["body"].as_str().unwrap().to_lowercase();
        assert!(
            wire.starts_with("get /users ") && wire.contains("x-edit: unsaved"),
            "{wire}"
        );
        let window = text(7);
        assert_eq!(
            (window["open"].as_str(), window["sending"].as_bool()),
            (Some("users/list"), Some(false))
        );
        assert_eq!(replies[8]["result"]["isError"], true);
        assert_eq!(h.state().wb.active_env.as_deref(), Some("dev"));

        // Without the token, or from a web page, the door stays shut.
        let raw = |headers: &str| {
            use std::io::{Read, Write};
            let mut conn = std::net::TcpStream::connect(&state.mcp_addr).unwrap();
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
            write!(
                conn,
                "POST /mcp HTTP/1.1\r\n{headers}content-length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut answer = String::new();
            conn.read_to_string(&mut answer).unwrap();
            answer.lines().next().unwrap_or_default().to_owned()
        };
        let token = format!("authorization: Bearer {}\r\n", state.mcp_token);
        assert!(raw(&token).contains(" 200 "));
        assert!(raw("authorization: Bearer guess\r\n").contains(" 401 "));
        assert!(raw(&format!("{token}origin: https://evil.test\r\n")).contains(" 403 "));

        // Switched off, the port is closed and the relay says why.
        h.state_mut().wb.mcp_window = false;
        h.step();
        assert_eq!(ws.load_state().mcp_addr, "");
        let mut out = Vec::new();
        let ask = format!("{}\n", messages[0]);
        apitool_core::mcp::relay(&ws, ask.as_bytes(), &mut out).unwrap();
        let answer = String::from_utf8(out).unwrap();
        assert!(
            answer.contains("-32000") && answer.contains("isn't open"),
            "{answer}"
        );
    }

    /// Settings' host and port are where it listens, and the relay follows. A change moves
    /// it once Settings lets go of the field: half a typed port would bind first.
    #[test]
    fn the_window_serves_mcp_where_settings_say() {
        let ws = workspace("mcp-bind");
        let free = || {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let pinged = || {
            let mut out = Vec::new();
            let ask = "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"ping\"}\n";
            apitool_core::mcp::relay(&ws, ask.as_bytes(), &mut out).unwrap();
            String::from_utf8(out).unwrap().contains("\"result\"")
        };
        let mut h = harness(ws.clone());
        let port = free();
        h.state_mut().wb.mcp_bind_port = port;
        h.state_mut().wb.mcp_window = true;
        h.step();
        assert_eq!(ws.load_state().mcp_addr, format!("127.0.0.1:{port}"));
        assert!(pinged());

        let other = free();
        h.state_mut().wb.mcp_bind_port = other;
        h.step();
        let addr = |p: u16| format!("127.0.0.1:{p}");
        assert_eq!(ws.load_state().mcp_addr, addr(port), "not while typing");
        h.state_mut().wb.mcp_rebind = true;
        h.step();
        assert_eq!(ws.load_state().mcp_addr, addr(other));
        assert!(pinged());
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(addr(port)).is_ok() {
            assert!(Instant::now() < deadline, "the old port stays open");
            std::thread::sleep(Duration::from_millis(10));
        }
        // One on every interface is reached on loopback.
        let any: std::net::SocketAddr = "0.0.0.0:80".parse().unwrap();
        assert_eq!(reach(any).to_string(), "127.0.0.1:80");
        h.state_mut().wb.settings = true;
        h.run();
        h.get_by_label("MCP").click();
        h.run();
        shot(&mut h, "72-settings-mcp");
        // A client that connects over HTTP has no workspace to read the token from: it's
        // shown, with the URL to post to, and copied with a click.
        let token = ws.load_state().mcp_token;
        h.get_by_label(&format!(
            "Serving this window on http://{}/mcp",
            addr(other)
        ));
        h.get_by_label(&token);
        // The token's Copy comes before the setup's.
        h.get_all_by_label("Copy").next().unwrap().click();
        h.run();
        assert_eq!(h.state().wb.status, "Copied the token");
    }

    /// The token and the passphrase are kept by the workspace, not by the window's saved
    /// state; a conflict asks before anything changes, naming requests as the tree does;
    /// and what a sync pulled shows at once, cookies and tokens included.
    #[test]
    fn sync_keeps_its_token_apart_and_asks_about_conflicts() {
        use crate::sync::Outcome;
        let ws = workspace("sync");
        let mut h = harness(ws.clone());
        let sync_button = || {
            egui_kittest::kittest::By::new()
                .role(Role::Button)
                .label("Sync")
        };
        h.run();
        assert!(h.query(sync_button()).is_none(), "nothing to sync with yet");
        h.state_mut().wb.settings = true;
        h.run();
        // The tab; the status bar's button is the one tested above and below.
        h.get_by_label("Sync").click();
        h.run();
        assert!(button(&h, "Sync now").accesskit_node().is_disabled());
        // Greyed with the reason beside it, the next thing to fill in.
        let why = |h: &Harness<'_, App>, text: &str| h.query_by_label(text).is_some();
        assert!(why(&h, "Fill in the repository and branch first"));

        h.state_mut().wb.remote.repo = "https://github.com/o/r".into();
        h.run();
        assert!(why(&h, "Paste a token first"));
        h.state_mut().wb.remote_token = "ghp_s3cret".into();
        h.run();
        assert!(!button(&h, "Sync now").accesskit_node().is_disabled());
        h.get_by_label("Cookies").click();
        h.run();
        assert!(
            button(&h, "Sync now").accesskit_node().is_disabled(),
            "cookies go encrypted: no passphrase, no sync"
        );
        assert!(why(
            &h,
            "Set a passphrase first: what's ticked goes encrypted"
        ));
        h.state_mut().wb.remote_passphrase = "pa55phrase".into();
        h.run();
        assert!(!button(&h, "Sync now").accesskit_node().is_disabled());
        shot(&mut h, "sync-settings");
        button(&h, "Close").click();
        h.run();
        assert_eq!(
            ws.sync_secret(crate::store::SYNC_TOKEN),
            Ok(Some("ghp_s3cret".into()))
        );
        assert_eq!(
            ws.sync_secret(crate::store::SYNC_PASSPHRASE),
            Ok(Some("pa55phrase".into()))
        );
        assert!(h.state().wb.remote_token.is_empty() && h.state().wb.remote_passphrase.is_empty());
        let state = ws.load_state();
        assert_eq!(state.remote.path(), "o/r");
        assert!(state.remote.share.cookies && !state.remote.share.secrets);
        let saved = serde_json::to_string(&state).unwrap();
        assert!(
            !saved.contains("s3cret") && !saved.contains("pa55"),
            "{saved}"
        );
        assert!(h.query(sync_button()).is_some());

        let both = vec![
            "collections/users/list.toml".into(),
            "environments/dev.toml".into(),
        ];
        h.state()
            .wb
            .tx
            .send(Msg::Synced(Ok(Outcome::Conflicts(both))))
            .unwrap();
        h.run();
        h.get_by_label("users/list");
        h.get_by_label("environments/dev");
        shot(&mut h, "sync-conflict");
        button(&h, "Cancel").click();
        h.run();
        assert!(h.state().wb.dialog.is_none() && !h.state().wb.syncing);

        ws.create_request(&ws.collections(), "pulled").unwrap();
        let jar = apitool_core::cookies::Jar::default();
        let site = reqwest::Url::parse("http://h.test/").unwrap();
        jar.set(&site, "sid", "pulled-c00kie").unwrap();
        ws.save_cookies(&jar.to_json().unwrap()).unwrap();
        let token = r#"{"pulled":{"token":"pulled-t0ken","expires":4102444800,"refresh":null}}"#;
        ws.save_tokens(token).unwrap();
        let synced = Outcome::Synced {
            pulled: 1,
            pushed: 0,
        };
        h.state().wb.tx.send(Msg::Synced(Ok(synced))).unwrap();
        h.run();
        assert!(
            h.state().wb.status.contains("1 files came in"),
            "{}",
            h.state().wb.status
        );
        h.get_by_label("pulled");
        let rows = h.state().wb.cookies.rows();
        assert!(rows.iter().any(|r| r.value == "pulled-c00kie"));
        assert!(crate::auth::export().contains("pulled-t0ken"));
    }

    /// Set to, the window syncs when it opens and again once the time is up, with nothing
    /// to click and while left untouched; never under Settings (a repository half typed).
    /// One that started by itself and changed nothing says nothing.
    #[test]
    fn the_workspace_syncs_by_itself_as_often_as_settings_say() {
        use crate::sync::Outcome;
        let ws = workspace("auto-sync");
        ws.set_sync_secret(crate::store::SYNC_TOKEN, "t0k").unwrap();
        let mut state = ws.load_state();
        state.remote.repo = "o/r".into();
        ws.save_state(&state);
        let mut h = harness(ws);
        // No network in tests: a sync fails at its first step, which shows it started.
        let offline = Some(Err("offline".to_owned()));
        h.state_mut().wb.client = Arc::new(tokio::sync::OnceCell::new_with(offline));
        let tried = |h: &mut Harness<'_, App>| {
            wait(h, |app| !app.wb.syncing);
            std::mem::take(&mut h.state_mut().wb.status).contains("offline")
        };
        h.run();
        assert!(!tried(&mut h), "only when asked unless set");

        h.state_mut().wb.remote.every = 5;
        h.run();
        assert!(tried(&mut h), "when the window opens");
        h.run();
        assert!(!tried(&mut h), "not again before its time");
        // Woken for it, untouched: no repaint asked for at all reads as Duration::MAX.
        let delay = h.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        let due = Duration::from_secs(4 * 60)..=Duration::from_secs(5 * 60);
        assert!(due.contains(&delay), "{delay:?}");

        h.state_mut().wb.synced_at = Some(Instant::now() - Duration::from_secs(5 * 60));
        h.state_mut().wb.settings = true;
        h.run();
        assert!(!tried(&mut h), "not under Settings");
        h.state_mut().wb.settings = false;
        h.run();
        assert!(tried(&mut h), "once the time is up");

        h.state_mut().wb.status = "Tests: 1/1 passed".into();
        let unchanged = Outcome::Synced {
            pulled: 0,
            pushed: 0,
        };
        h.state().wb.tx.send(Msg::Synced(Ok(unchanged))).unwrap();
        h.run();
        assert_eq!(h.state().wb.status, "Tests: 1/1 passed");
    }

    // fb20261116a: a first sync pulled 501 files one by one for ~4 minutes; each focus
    // change meanwhile brought the tree and the database into step, pruned files the pull
    // had just written, and the sync then pushed them as deletions: two requests vanished
    // from the repository every machine shares. Until the pull is done, the tree is the
    // sync's alone.
    #[test]
    fn regression_fb20261116a_focus_leaves_a_pulling_tree_alone() {
        let ws = workspace("pulling");
        ws.create_request(&ws.collections(), "kept").unwrap();
        ws.sync().unwrap();
        let mut h = harness(ws.clone());
        let id = crate::store::new_id();
        let pulled = format!("collections/{id}.toml");
        std::fs::write(
            ws.root.join(&pulled),
            "name = \"pulled\"\nmethod = \"GET\"\nurl = \"http://x\"\n",
        )
        .unwrap();
        let in_db = |ws: &Workspace| ws.tree_files().unwrap().iter().any(|(p, _)| *p == pulled);

        h.state_mut().wb.syncing = true;
        h.state_mut().wb.sync();
        assert!(
            !in_db(&ws),
            "the window read the tree in while a remote sync was still writing it"
        );
        assert!(ws.root.join(&pulled).exists());

        h.state_mut().wb.syncing = false;
        h.state_mut().wb.sync();
        assert!(
            in_db(&ws),
            "once the sync is done, focus reads the tree in again"
        );
    }

    #[test]
    fn every_shortcut_does_its_own_thing() {
        let ws = workspace("shortcuts");
        let dir = ws.collections();
        let paths: Vec<PathBuf> = (["a", "b", "c"].iter())
            .map(|name| ws.create_request(&dir, name).unwrap())
            .collect();
        let mut h = harness(ws);
        h.run();
        for path in paths {
            h.state_mut().wb.activate(path, true);
            h.run();
        }
        let open = |h: &Harness<'_, App>| h.state().wb.open.as_ref().unwrap().name();
        let press = |h: &mut Harness<'_, App>, key: KeyboardShortcut| {
            h.key_press_modifiers(key.modifiers, key.logical_key);
            h.run();
        };
        // Around and back, then the first and the last.
        press(&mut h, NEXT_TAB);
        assert_eq!(open(&h), "a");
        press(&mut h, PREV_TAB);
        assert_eq!(open(&h), "c");
        press(&mut h, KeyboardShortcut::new(Modifiers::COMMAND, Key::Num1));
        assert_eq!(open(&h), "a");
        press(&mut h, KeyboardShortcut::new(Modifiers::COMMAND, Key::Num9));
        assert_eq!(open(&h), "c");

        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://127.0.0.1:1/x".into();
        press(&mut h, SAVE_AS);
        let dialog = |h: &mut Harness<'_, App>| h.state_mut().wb.dialog.take();
        assert!(matches!(
            dialog(&mut h),
            Some(Dialog::Name {
                kind: NameKind::SaveAs { .. },
                ..
            })
        ));
        assert!(
            h.state().wb.open.as_ref().unwrap().dirty(),
            "saved over by Ctrl+S"
        );
        press(&mut h, SEND_DOWNLOAD);
        assert!(matches!(
            dialog(&mut h),
            Some(Dialog::SaveBody { download: true, .. })
        ));
        assert!(h.state().wb.pending.is_empty(), "sent by Ctrl+Enter");
        press(&mut h, KEYED_ACTIONS[0].0);
        assert!(matches!(
            dialog(&mut h),
            Some(Dialog::Name {
                kind: NameKind::NewFolder(_),
                ..
            })
        ));
        press(&mut h, RENAME);
        let rename = dialog(&mut h);
        assert!(
            matches!(&rename, Some(Dialog::Name { kind: NameKind::Rename(_), name, .. }) if name == "c")
        );
        let shown = !h.state().wb.hide_sidebar;
        press(&mut h, KEYED_ACTIONS[2].0);
        assert_eq!(h.state().wb.hide_sidebar, shown);
        press(&mut h, CODE);
        assert!(h.state().wb.code);

        // Zoom is the text size, shown at once; ⌘= is ⌘+ unshifted.
        let size = |h: &Harness<'_, App>| {
            let body = h.ctx.global_style().text_styles[&egui::TextStyle::Body].size;
            (h.state().wb.appearance.size, body.round())
        };
        press(&mut h, ZOOM_IN);
        assert_eq!(size(&h), (14.0, 14.0));
        press(&mut h, ZOOM_IN_SECONDARY);
        assert_eq!(size(&h), (15.0, 15.0));
        press(&mut h, ZOOM_OUT);
        assert_eq!(size(&h), (14.0, 14.0));
        press(&mut h, ZOOM_RESET);
        assert_eq!(size(&h), (13.0, 13.0));
        assert_eq!(
            h.ctx.zoom_factor(),
            1.0,
            "one scale: egui's own zoom stays out"
        );
        press(&mut h, KEYED_ACTIONS[4].0);
        assert!(matches!(h.state().wb.dialog, Some(Dialog::Shortcuts)));
        // Like the other keys, not while a dialog is open.
        press(&mut h, ZOOM_IN);
        assert_eq!(size(&h), (13.0, 13.0));
    }

    /// Zoom keys can't go past what Settings offers, and the size they leave is the one
    /// the next start comes up with.
    #[test]
    fn zoom_is_clamped_and_kept_across_a_restart() {
        let root = workspace("zoom").root.clone();
        let start = || {
            let mut h = harness(Workspace::open(root.clone()).unwrap());
            h.run();
            h
        };
        let press = |h: &mut Harness<'_, App>, key: KeyboardShortcut, times: usize| {
            for _ in 0..times {
                h.key_press_modifiers(key.modifiers, key.logical_key);
                h.run();
            }
            h.state().wb.appearance.size
        };
        let body = |h: &Harness<'_, App>| {
            (h.ctx.global_style().text_styles[&egui::TextStyle::Body].size).round()
        };
        let mut h = start();
        assert_eq!(press(&mut h, ZOOM_IN, 20), 24.0);
        drop(h);
        let mut h = start();
        assert_eq!((h.state().wb.appearance.size, body(&h)), (24.0, 24.0));
        assert_eq!(press(&mut h, ZOOM_OUT, 20), 9.0);
        assert_eq!(press(&mut h, ZOOM_RESET, 1), 13.0);
        drop(h);
        let h = start();
        assert_eq!((h.state().wb.appearance.size, body(&h)), (13.0, 13.0));
    }

    /// Off a Mac, keys read as they're printed on the keyboard, as other apps write them:
    /// egui spells out "Ctrl+Backslash".
    #[test]
    fn shortcut_keys_read_as_their_symbols() {
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Windows);
        let key = |k| shortcut_label(&ctx, &KeyboardShortcut::new(Modifiers::COMMAND, k));
        let keys = [key(Key::Backslash), key(Key::Comma), key(Key::K)];
        assert_eq!(keys, ["Ctrl+\\", "Ctrl+,", "Ctrl+K"]);
    }

    /// Ctrl+/ shows the empty response pane's list, for when a response covers it; Ctrl+K
    /// finds it too.
    #[test]
    fn shortcut_help_lists_the_keys_and_esc_closes_it() {
        let mut h = harness(workspace("shortcut-help"));
        h.run();
        let known = "Go to a request, folder or action";
        assert!(
            h.query_by_label(known).is_none(),
            "no request open: no pane list"
        );
        let help = KEYED_ACTIONS[4].0;
        h.key_press_modifiers(help.modifiers, help.logical_key);
        h.run();
        shot(&mut h, "97-keyboard-shortcuts");
        assert!(h.query_by_label(known).is_some());
        let key = |k: &KeyboardShortcut| shortcut_label(&h.ctx, k);
        assert!(h.query_by_label(&key(&SWITCH)).is_some(), "with its key");
        // Twice since 11-02: the code editors' toggle comment has the same key.
        assert!(
            h.query_all_by_label(&key(&help)).next().is_some(),
            "its own key listed too"
        );
        // Called what Ctrl+K calls it: "Sidebar" there read as another thing.
        assert!(h.query_by_label("Show or hide the sidebar").is_some());
        h.key_press(Key::Escape);
        h.run();
        assert!(h.state().wb.dialog.is_none());
        assert!(h.query_by_label(known).is_none());

        h.key_press_modifiers(SWITCH.modifiers, SWITCH.logical_key);
        h.run();
        let hint = Some("Go to a request, folder, environment or action");
        (h.get_all_by_role(Role::TextInput))
            .find(|n| n.accesskit_node().placeholder() == hint)
            .unwrap()
            .type_text("keyboard");
        h.run();
        h.key_press(Key::Enter);
        h.run();
        assert!(matches!(h.state().wb.dialog, Some(Dialog::Shortcuts)));
    }

    /// New requests land where the user is in the tree: the folder last clicked, else the
    /// open request's folder, not always the top level. F2 and Delete (shown in the row
    /// menus) are for that folder too, but Delete only after a click in the tree: a stray
    /// one elsewhere mustn't offer to delete the open request.
    #[test]
    fn new_requests_and_keys_follow_where_the_tree_is() {
        let ws = workspace("tree-at");
        let top = ws.collections();
        let api = ws.create_folder(&top, "api").unwrap();
        let users = ws.create_folder(&top, "users").unwrap();
        let r = ws.create_request(&api, "r").unwrap();
        let mut h = harness(ws);
        h.run();
        let press = |h: &mut Harness<'_, App>, key: KeyboardShortcut| {
            h.key_press_modifiers(key.modifiers, key.logical_key);
            h.run();
            h.state_mut().wb.dialog.take()
        };
        let new_in = |h: &mut Harness<'_, App>| {
            h.key_press_modifiers(NEW_REQUEST.modifiers, NEW_REQUEST.logical_key);
            h.run();
            shot(h, "68-new-request-where");
            h.state_mut().wb.dialog.take()
        };
        let new_in = |h: &mut Harness<'_, App>| match new_in(h) {
            Some(Dialog::Name {
                kind: NameKind::NewRequest(dir),
                ..
            }) => dir,
            _ => panic!("no New request dialog"),
        };
        let renames = |dialog: Option<Dialog>| match dialog {
            Some(Dialog::Name {
                kind: NameKind::Rename(path),
                ..
            }) => path,
            _ => panic!("no Rename dialog"),
        };
        assert_eq!(new_in(&mut h), top, "nothing open yet");
        h.get_by_label("api").click();
        h.run();
        h.get_all_by_label("r").next().unwrap().click();
        h.run();
        assert_eq!(new_in(&mut h), api, "beside the open request");
        h.get_by_label("users").click();
        h.run();
        shot(&mut h, "69-tree-folder-at");
        assert_eq!(new_in(&mut h), users, "in the folder clicked");
        assert_eq!(renames(press(&mut h, RENAME)), users);
        let delete = KeyboardShortcut::new(Modifiers::NONE, Key::Delete);
        assert!(matches!(press(&mut h, delete), Some(Dialog::Delete(p)) if p == [users.clone()]));
        h.get_all_by_label("users")
            .next()
            .unwrap()
            .click_secondary();
        h.run();
        shot(&mut h, "70-folder-menu-keys");
        let rename = button(&h, "Rename")
            .accesskit_node()
            .label()
            .unwrap_or_default();
        assert!(rename.contains("F2"), "{rename}");
        h.key_press(Key::Escape);
        h.run();

        // A click outside the tree: F2 is the open request's again, Delete nobody's. (The
        // folder pages, which the clicks opened, out of the way first.)
        for _ in 0..h.state().wb.folders.len() {
            h.get_all_by_label("Close the folder settings")
                .next()
                .unwrap()
                .click();
            h.run();
        }
        h.get_by_label("Send request").click();
        h.run();
        assert!(press(&mut h, delete).is_none(), "a stray Delete");
        assert_eq!(renames(press(&mut h, RENAME)), r);
        // Opening a request moves the tree to it.
        h.get_all_by_label("r").next().unwrap().click();
        h.run();
        assert_eq!(h.state().wb.tree_folder, None);
    }

    /// Scripts and docs start empty: grey example text in the box read as if a script were
    /// already set. The old text is a template a click away, offered only while empty.
    #[test]
    fn scripts_and_docs_start_empty_with_a_template_to_insert() {
        let mut h = with_request("template");
        let offered = |h: &Harness<'_, App>| {
            let by = egui_kittest::kittest::By::new().role(Role::Button);
            h.query(by.label_contains("Insert template")).is_some()
        };
        for (tab, written) in [
            (ReqTab::Scripts, "// Runs after the response arrives."),
            (ReqTab::Docs, "## What it's for"),
        ] {
            h.state_mut().wb.req_tab = tab;
            h.run();
            shot(&mut h, &format!("71-template-{}", written.len()));
            button(&h, "Insert template").click();
            h.run();
            let req = draft(&h);
            let text = match tab {
                ReqTab::Scripts => &req.tests,
                _ => &req.description,
            };
            assert!(text.starts_with(written), "{text}");
            assert!(!offered(&h), "only while empty");
        }
    }

    /// Docs read as written: Preview lays the Markdown out (a heading, a link) in place of
    /// its source, Write brings the source back, and empty docs say so rather than show a
    /// blank pane.
    #[test]
    fn docs_preview_lays_out_the_markdown() {
        let mut h = with_request("docs-preview");
        h.state_mut().wb.req_tab = ReqTab::Docs;
        h.run();
        let editor = || egui_kittest::kittest::By::new().role(Role::MultilineTextInput);
        assert!(h.query(editor()).is_some());
        h.get_by_label("Preview").click();
        h.run();
        h.get_by_label("Nothing written yet.");
        let source = "# Orders\n\nSee [the guide](https://example.com/guide).";
        h.state_mut().wb.open.as_mut().unwrap().draft.description = source.into();
        h.run();
        shot(&mut h, "72-docs-preview");
        assert!(h.query_by_label("Nothing written yet.").is_none());
        assert!(h.query(editor()).is_none(), "the source isn't shown");
        h.get_by_label("Orders");
        // Asked of the window, which main hands to the browser (`OpenLinks`).
        h.get_by_label("the guide").click();
        let opened = (0..3).any(|_| {
            h.step();
            let commands = &h.output().platform_output.commands;
            commands.iter().any(|c| {
                matches!(c, egui::OutputCommand::OpenUrl(o) if o.url == "https://example.com/guide")
            })
        });
        assert!(opened, "the link opens its page");
        h.get_by_label("Write").click();
        h.run();
        assert!(h.query(editor()).is_some());
        assert_eq!(draft(&h).description, source);
    }

    /// Not a check: prints what one frame costs in the states that look heavy, with the
    /// pointer moving as it does over a window (each move is a repaint).
    /// `cargo test --release --lib frame_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn frame_cost() {
        let time = |h: &mut Harness<'_, App>, what: &str| {
            h.run();
            let start = Instant::now();
            for i in 0..40 {
                let x = 300.0 + (i % 2) as f32 * 200.0;
                h.event(egui::Event::PointerMoved(egui::pos2(x, 400.0)));
                h.step();
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / 40.0;
            println!("{what:<40} {ms:6.2} ms/frame");
        };
        let mut h = with_request("frame-cost");
        time(&mut h, "request open, Params");
        let json = |n: usize| {
            let rows: Vec<String> = (0..n)
                .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
                .collect();
            format!("[\n{}\n]", rows.join(",\n"))
        };
        // Just under MAX_EDIT: bigger bodies aren't laid out for editing.
        let body = json(2_400);
        println!("(body {} KB)", body.len() / 1024);
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json { text: body.clone() };
        h.state_mut().wb.req_tab = ReqTab::Body;
        time(&mut h, "JSON request body, Body tab");
        let spent = std::cell::Cell::new(Duration::ZERO);
        let mut alone = Harness::new_ui(|ui| {
            let start = Instant::now();
            crate::syntax::layouter(Some(Lang::Json))(ui, &body.as_str(), 600.0);
            spent.set(spent.get() + start.elapsed());
        });
        alone.run();
        spent.set(Duration::ZERO);
        for _ in 0..40 {
            alone.step();
        }
        let ms = spent.get().as_secs_f64() * 1000.0 / 40.0;
        println!("{:<40} {ms:6.2} ms/frame", "  of which the JSON layouter");
        h.state_mut().wb.code = true;
        time(&mut h, "  + code panel");
        h.state_mut().wb.code = false;
        h.state_mut().wb.req_tab = ReqTab::Headers;
        time(&mut h, "Headers tab");
        h.state_mut().wb.req_tab = ReqTab::Params;
        show_response(&mut h, "application/json", json(20_000));
        time(&mut h, "1 MB JSON response");
        h.state_mut().wb.response = None;

        let ws = workspace("frame-cost-tree");
        let top = ws.collections();
        for f in 0..20 {
            let dir = ws.create_folder(&top, &format!("f{f}")).unwrap();
            for r in 0..50 {
                ws.create_request(&dir, &format!("r{r}")).unwrap();
            }
        }
        let mut h = harness(ws);
        h.run();
        time(&mut h, "tree: 20 folders x 50, closed");
        h.state_mut().wb.tree_filter = "r1".into();
        time(&mut h, "tree filtered (all open)");
    }

    /// 0.163.5 feedback: 「已渲染的畫面越是豐富，滑鼠游標在上面快速移動 10 秒，一樣會飆高」.
    /// A frame the pointer changes (a row lit, a tooltip) was rasterised whole on the VDI's
    /// software renderer, and a richer window costs more to rasterise. Swept over a rich
    /// one, nearly every changed frame is now drawn in part, a few percent of the window,
    /// over the kept picture; and each part, with the picture before it, comes to the
    /// whole frame (`check_part`; pixel for pixel on a GPU in the ignored test below).
    #[test]
    fn regression_fb20261127c_a_pointer_over_a_rich_window_redraws_only_what_it_changes() {
        let ws = workspace("rich-sweep");
        let top = ws.collections();
        let mut first = None;
        for f in 0..6 {
            let dir = ws.create_folder(&top, &format!("Service {f}")).unwrap();
            for r in 0..8 {
                first.get_or_insert(ws.create_request(&dir, &format!("request {r}")).unwrap());
            }
        }
        let mut h = harness(ws);
        h.state_mut().wb.tree_filter = "request".into();
        h.state_mut().wb.activate(first.unwrap(), true);
        let rows: Vec<String> = (0..2_000)
            .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}"}}"#))
            .collect();
        let body = format!("[\n{}\n]", rows.join(",\n"));
        show_response(&mut h, "application/json", body);
        h.run();
        let mut painted = crate::paint::Painted::default();
        painted.part = true;
        let (mut last, mut drawn, mut parts, mut area) = (Vec::new(), 0, 0, 0.0);
        for y in (60..760).step_by(140) {
            for x in (0..1200).step_by(20) {
                h.event(egui::Event::PointerMoved(egui::pos2(x as f32, y as f32)));
                h.step();
                let out = h.output();
                let prims = h.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                let target = h.ctx.input(crate::paint::Target::of);
                let must = !out.textures_delta.is_empty();
                match painted.judge(&prims, target, must, true, Instant::now()).0 {
                    eframe::Paint::Skip => continue,
                    eframe::Paint::Part(part) => {
                        let rect = part[0].clip_rect;
                        crate::paint::check_part(&last, &prims, rect, 1.0)
                            .unwrap_or_else(|e| panic!("pointer at {x},{y}: {e}"));
                        (parts, area) = (parts + 1, area + rect.area());
                    }
                    _ => {}
                }
                drawn += 1;
                last = prims;
            }
        }
        assert!(drawn > 20, "the sweep changed the picture {drawn} times");
        assert!(parts * 10 >= drawn * 8, "{parts} of {drawn} drawn in part");
        let share = area / parts as f32 / (1200.0 * 800.0);
        assert!(share < 0.1, "each part {:.1}% of the window", share * 100.0);
    }

    /// A frame drawn in part over the kept picture comes out, pixel for pixel, as the
    /// same frame drawn whole, through egui-wgpu's own renderer: the pointer swept over a
    /// rich window (tree, a 112 KB JSON body, a 1 MB response), at 100 % and at the VDI's
    /// 175 %, whose fractional pixels test the cut to whole pixels. Needs a GPU or a
    /// software adapter (Metal on the Mac, WARP on Windows), which CI's Linux lacks:
    /// `cargo test --release --lib part_drawn_frames -- --ignored`
    #[test]
    #[ignore]
    fn part_drawn_frames_come_out_as_whole_ones_on_the_gpu() {
        use eframe::egui_wgpu::{self, wgpu};
        let json = |n: usize| {
            let rows: Vec<String> = (0..n)
                .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
                .collect();
            format!("[\n{}\n]", rows.join(",\n"))
        };
        for scale in [1.0, 1.75] {
            // kittest hands every frame's texture changes to this renderer from the start.
            let rs = egui_kittest::wgpu::create_render_state(
                egui_kittest::wgpu::default_wgpu_setup(),
                egui_wgpu::RendererOptions::PREDICTABLE,
            );
            let ws = workspace("part-gpu");
            let top = ws.collections();
            let mut first = None;
            for f in 0..12 {
                let dir = ws.create_folder(&top, &format!("Service {f}")).unwrap();
                for r in 0..8 {
                    first.get_or_insert(ws.create_request(&dir, &format!("request {r}")).unwrap());
                }
            }
            let mut h = Harness::builder()
                .with_size([1200.0, 800.0])
                .with_pixels_per_point(scale)
                .renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(
                    rs.clone(),
                ))
                .build_eframe(|_| App::new(ws, "test".into()));
            h.state_mut().wb.tree_filter = "request".into();
            h.state_mut().wb.activate(first.unwrap(), true);
            h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json { text: json(2_400) };
            h.state_mut().wb.req_tab = ReqTab::Body;
            show_response(&mut h, "application/json", json(20_000));
            h.run();
            let px = |v: f32| (v * scale).round() as u32;
            let size = wgpu::Extent3d {
                width: px(1200.0),
                height: px(800.0),
                depth_or_array_layers: 1,
            };
            let texture = |label| {
                rs.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: rs.target_format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            };
            let (whole, kept) = (texture("whole"), texture("kept"));
            let screen = egui_wgpu::ScreenDescriptor {
                size_in_pixels: [size.width, size.height],
                pixels_per_point: scale,
            };
            let clear = h.ctx.global_style().visuals.panel_fill;
            let draw = |into: &wgpu::Texture, prims: &[egui::ClippedPrimitive], load: bool| {
                let mut renderer = rs.renderer.write();
                let mut encoder = rs.device.create_command_encoder(&Default::default());
                let user =
                    renderer.update_buffers(&rs.device, &rs.queue, &mut encoder, prims, &screen);
                let view = into.create_view(&Default::default());
                let c = clear.to_normalized_gamma_f32().map(f64::from);
                let ops = wgpu::Operations {
                    load: match load {
                        true => wgpu::LoadOp::Load,
                        false => wgpu::LoadOp::Clear(wgpu::Color {
                            r: c[0],
                            g: c[1],
                            b: c[2],
                            a: c[3],
                        }),
                    },
                    store: wgpu::StoreOp::Store,
                };
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            resolve_target: None,
                            ops,
                            depth_slice: None,
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime();
                renderer.render(&mut pass, prims, &screen);
                drop(pass);
                rs.queue.submit(user.into_iter().chain([encoder.finish()]));
            };
            let read = |from: &wgpu::Texture| -> Vec<u8> {
                let row = (size.width * 4).div_ceil(256) * 256;
                let buffer = rs.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: u64::from(row * size.height),
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let mut encoder = rs.device.create_command_encoder(&Default::default());
                encoder.copy_texture_to_buffer(
                    from.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(row),
                            rows_per_image: None,
                        },
                    },
                    size,
                );
                rs.queue.submit([encoder.finish()]);
                buffer
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, |r| r.unwrap());
                (rs.device)
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    })
                    .unwrap();
                let data = buffer.slice(..).get_mapped_range().unwrap();
                let unpadded = (size.width * 4) as usize;
                (data.chunks_exact(row as usize))
                    .flat_map(|r| &r[..unpadded])
                    .copied()
                    .collect()
            };
            let mut painted = crate::paint::Painted::default();
            (painted.part, painted.clear) = (true, clear);
            let (mut parts, mut drawn, mut seen) = (0, 0, (0, 0));
            for y in (40..760).step_by(80) {
                for x in (0..1200).step_by(12) {
                    h.event(egui::Event::PointerMoved(egui::pos2(x as f32, y as f32)));
                    h.step();
                    let out = h.output();
                    // Textures changed (kittest took the change itself): drawn whole.
                    let textures = (
                        h.ctx.fonts(|f| f.font_atlas_fill_ratio()).to_bits(),
                        h.ctx.tex_manager().read().allocated().count(),
                    );
                    let must = textures != seen;
                    seen = textures;
                    let prims = h.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    let target = h.ctx.input(crate::paint::Target::of);
                    let paint = painted.judge(&prims, target, must, true, Instant::now()).0;
                    match &paint {
                        eframe::Paint::Skip => {}
                        eframe::Paint::All | eframe::Paint::Keep => draw(&kept, &prims, false),
                        eframe::Paint::Part(part) => {
                            draw(&kept, part, true);
                            parts += 1;
                        }
                    }
                    if matches!(paint, eframe::Paint::Skip) {
                        continue;
                    }
                    drawn += 1;
                    draw(&whole, &prims, false);
                    let (a, b) = (read(&whole), read(&kept));
                    let unlike = a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| p != q).count();
                    if unlike > 0 {
                        let save = |name: &str, bytes: Vec<u8>| {
                            let img =
                                image::RgbaImage::from_raw(size.width, size.height, bytes).unwrap();
                            img.save(format!("/tmp/apitool-part-{name}.png")).unwrap();
                        };
                        save("whole", a);
                        save("kept", b);
                        panic!(
                            "at {scale}x, frame drawn {drawn} (pointer at {x},{y}): {unlike} pixels unlike; /tmp/apitool-part-*.png"
                        );
                    }
                }
            }
            assert!(parts * 10 > drawn * 8, "{parts} of {drawn} drawn in part");
            println!("{scale}x: {drawn} frames drawn, {parts} of them in part, each as whole");
        }
    }

    /// Not a check: the pointer swept over the whole window, line by line, as in the
    /// VDI report ("the richer the screen, the higher the CPU"). Per screen: what a frame
    /// costs the app and the tessellator (every frame pays both, drawn or not), and how
    /// many of the frames came to a new picture (each of those is rasterised on the CPU
    /// under WARP), with the triangles a drawn one holds.
    /// `cargo test --release --lib pointer_sweep_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn pointer_sweep_cost() {
        let sweep = |h: &mut Harness<'_, App>, what: &str| {
            h.run();
            let mut painted = crate::paint::Painted::default();
            painted.part = true;
            let (mut ui, mut tess, mut frames, mut drawn, mut tris) =
                (Duration::ZERO, Duration::ZERO, 0, 0, 0usize);
            let (mut parts, mut area) = (0, 0.0);
            for y in (40..760).step_by(40) {
                for x in (0..1200).step_by(12) {
                    let pos = egui::pos2(x as f32, y as f32);
                    h.event(egui::Event::PointerMoved(pos));
                    let start = Instant::now();
                    h.step();
                    ui += start.elapsed();
                    let start = Instant::now();
                    let out = h.output();
                    let prims = h.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    let target = h.ctx.input(crate::paint::Target::of);
                    let now = Instant::now();
                    let paint = painted.judge(&prims, target, false, true, now).0;
                    let draw = !matches!(paint, eframe::Paint::Skip);
                    if let eframe::Paint::Part(part) = &paint {
                        parts += 1;
                        area += part[0].clip_rect.area();
                    }
                    tess += start.elapsed();
                    frames += 1;
                    if draw {
                        drawn += 1;
                        tris = tris.max(
                            prims
                                .iter()
                                .map(|p| match &p.primitive {
                                    egui::epaint::Primitive::Mesh(m) => m.indices.len() / 3,
                                    egui::epaint::Primitive::Callback(_) => 0,
                                })
                                .sum(),
                        );
                    }
                }
            }
            let per = |d: Duration| d.as_secs_f64() * 1000.0 / frames as f64;
            let window = 1200.0 * 800.0;
            println!(
                "{what:<34} ui {:5.2} ms  tessellate+judge {:5.2} ms  drawn {drawn:4}/{frames}  ≤{tris} triangles; {parts} in part, {:.1}% of the window each",
                per(ui),
                per(tess),
                100.0 * area / parts.max(1) as f32 / window
            );
        };
        let json = |n: usize| {
            let rows: Vec<String> = (0..n)
                .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
                .collect();
            format!("[\n{}\n]", rows.join(",\n"))
        };
        let ws = workspace("sweep-cost");
        let top = ws.collections();
        let mut first = None;
        for f in 0..12 {
            let dir = ws.create_folder(&top, &format!("Service {f}")).unwrap();
            for r in 0..8 {
                let id = ws.create_request(&dir, &format!("request {r}")).unwrap();
                first.get_or_insert(id);
            }
        }
        let mut h = harness(ws);
        h.state_mut().wb.tree_filter = "request".into();
        h.state_mut().wb.activate(first.unwrap(), true);
        sweep(&mut h, "tree open, request on Params");
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json { text: json(2_400) };
        h.state_mut().wb.req_tab = ReqTab::Body;
        sweep(&mut h, "+ 112 KB JSON body, Body tab");
        h.state_mut().wb.req_tab = ReqTab::Headers;
        show_response(&mut h, "application/json", json(20_000));
        sweep(&mut h, "+ 1 MB JSON response, Pretty");
        h.state_mut().wb.req_tab = ReqTab::Body;
        sweep(&mut h, "+ the body tab again");
        h.state_mut().wb.code = true;
        sweep(&mut h, "+ code panel");
    }

    /// Not a check: RAM after rounds of what the VDI report did (open a request, send,
    /// close its tab; open a WebSocket, connect, disconnect, close), to tell a leak (up
    /// every round) from memory the allocator keeps (flat after the first rounds).
    /// `cargo test --release --lib memory_over_use -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn memory_over_use() {
        let kb = || memory_stats::memory_stats().unwrap().physical_mem >> 10;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let socket_addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Ok(mut ws) = tungstenite::accept(s) else {
                        return;
                    };
                    let _ = ws.send(tungstenite::Message::text("hello"));
                    while ws.read().is_ok() {}
                });
            }
        });
        let body = format!("[{}]", vec![r#"{"id": 1, "name": "item"}"#; 400].join(","));
        let ws = workspace("memory-over-use");
        let top = ws.collections();
        let http = ws.create_request(&top, "http").unwrap();
        let socket = ws.create_request(&top, "socket").unwrap();
        let url = crate::http::tests::json_server(body);
        ws.save_request(
            &http,
            &Request {
                url,
                ..Default::default()
            },
        )
        .unwrap();
        let url = format!("ws://{socket_addr}/");
        let method = "WS".into();
        (ws.save_request(
            &socket,
            &Request {
                method,
                url,
                ..Default::default()
            },
        ))
        .unwrap();
        let mut h = harness(ws);
        h.run();
        // APITOOL_RENDER=1 also draws every tab before it closes, through wgpu (WARP on a
        // VM without a GPU, like the VDI), to see whether the renderer's memory grows.
        let render = std::env::var_os("APITOOL_RENDER").is_some();
        let close = |h: &mut Harness<'_, App>| {
            if render {
                h.render().unwrap();
            }
            h.key_press_modifiers(Modifiers::COMMAND, Key::W);
            h.run();
            assert!(h.state().wb.open.is_none());
        };
        let hello = |app: &App| {
            let events = app
                .wb
                .stream
                .as_ref()
                .map(|s| s.events())
                .unwrap_or_default();
            events.iter().any(|(_, e)| matches!(e, Event::In(_)))
        };
        println!("start: {} KB", kb());
        for round in 1..=10 {
            for _ in 0..20 {
                h.state_mut().wb.activate(http.clone(), true);
                h.run();
                h.get_by_label("Send").click();
                wait(&mut h, |app| {
                    app.wb.pending.is_empty() && app.wb.response.is_some()
                });
                close(&mut h);
                h.state_mut().wb.activate(socket.clone(), true);
                h.run();
                h.get_by_label("Connect").click();
                wait_live(&mut h, hello);
                h.get_by_label("Disconnect").click();
                wait(&mut h, |app| {
                    app.wb.stream.as_ref().is_some_and(|s| !s.live)
                });
                close(&mut h);
            }
            println!("after {:>3} of each: {} KB", round * 20, kb());
        }
    }

    /// Not a check: RAM, egui's per-widget memory and textures over rounds of fresh
    /// requests (a 100 KB JSON body edited, a 1 MB response viewed pretty, the tab closed,
    /// the request deleted), as a long session visits many. Growth every round is what a
    /// closed request leaves behind.
    /// `cargo test --release --lib memory_over_many_requests -- --ignored --nocapture`;
    /// on the Windows VM, `docs/scripts/win-memory.sh`.
    #[test]
    #[ignore]
    fn memory_over_many_requests() {
        // Private bytes on Windows; elsewhere the address space, which says nothing.
        let kb = || {
            let m = memory_stats::memory_stats().unwrap();
            (m.physical_mem >> 10, m.virtual_mem >> 10)
        };
        let rows = |n: usize| {
            let rows: Vec<String> = (0..n)
                .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
                .collect();
            format!("[\n{}\n]", rows.join(",\n"))
        };
        let url = crate::http::tests::json_server(rows(20_000));
        let ws = workspace("memory-many");
        let top = ws.collections();
        let mut h = harness(ws);
        h.run();
        let report = |h: &Harness<'_, App>, what: &str| {
            let data = h.ctx.memory(|m| m.data.len());
            let textures = h.ctx.tex_manager().read().allocated().count();
            let (ram, private) = kb();
            println!(
                "{what:<14} RAM {ram:>7} KB  private {private:>8} KB  egui data {data:>5}  textures {textures:>3}"
            );
        };
        report(&h, "start");
        for round in 1..=8 {
            for i in 0..20 {
                let ws = &h.state().wb.ws;
                let id = ws.create_request(&top, &format!("r{round}-{i}")).unwrap();
                let req = Request {
                    url: url.clone(),
                    method: "POST".into(),
                    body: Body::Json { text: rows(2_400) },
                    ..Default::default()
                };
                ws.save_request(&id, &req).unwrap();
                h.state_mut().wb.activate(id.clone(), true);
                h.state_mut().wb.req_tab = ReqTab::Body;
                h.run();
                let editor = h.get_by_role(egui::accesskit::Role::MultilineTextInput);
                editor.click();
                h.run();
                h.event(egui::Event::Text("x".into()));
                h.run();
                h.get_by_label("Send").click();
                wait(&mut h, |app| {
                    app.wb.pending.is_empty() && app.wb.response.is_some()
                });
                h.run();
                h.key_press_modifiers(Modifiers::COMMAND, Key::W);
                h.run();
                if h.query_by_label("Discard").is_some() {
                    h.get_by_label("Discard").click();
                    h.run();
                }
                h.state().wb.ws.delete(&id).unwrap();
                h.run();
            }
            report(&h, &format!("after {:>3}", round * 20));
        }
    }

    /// Not a check: prints what a big response and a chatty stream cost in RAM, for
    /// comparing builds. Run alone so other tests don't share the process:
    /// `cargo test --release memory_footprint -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn memory_footprint() {
        use std::io::{Read as _, Write as _};
        let rss = || memory_stats::memory_stats().unwrap().physical_mem >> 20;
        // Generated while it's written, so the server holds no copy in this process.
        let serve =
            |head: &'static str,
             (first, chunk, n, tail): (&'static str, String, usize, &'static str)| {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let addr = listener.local_addr().unwrap();
                std::thread::spawn(move || {
                    let (mut s, _) = listener.accept().unwrap();
                    let _ = s.read(&mut [0; 8192]);
                    let len = first.len() + chunk.len() * n + tail.len();
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\n{head}content-length: {len}\r\nconnection: close\r\n\r\n{first}"
                    );
                    for _ in 0..n {
                        if s.write_all(chunk.as_bytes()).is_err() {
                            return;
                        }
                    }
                    let _ = s.write_all(tail.as_bytes());
                });
                format!("http://{addr}")
            };
        let settle = |h: &mut Harness<'_, App>, done: &dyn Fn(&App) -> bool| {
            let mut peak = rss();
            for _ in 0..3000 {
                h.step();
                peak = peak.max(rss());
                if done(h.state()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            for _ in 0..5 {
                h.step();
            }
            peak
        };

        let mut h = with_request("memory");
        println!("idle: {} MiB", rss());

        // JSON as "[" + objects + "{}]": 15 MB is shown pretty, 100 MB is cut at 16 MiB.
        let object = r#"{"id":12345,"name":"abcdefghijklmnopqrstuvwxyz","ok":true},"#;
        let chunk = object.repeat(64 * 1024 / object.len());
        for mb in [15, 100] {
            let n = mb * 1024 * 1024 / chunk.len();
            let body = ("[", chunk.clone(), n, "{}]");
            h.state_mut().wb.open.as_mut().unwrap().draft.url =
                serve("content-type: application/json\r\n", body);
            h.get_by_label("Send").click();
            let peak = settle(&mut h, &|app| {
                app.wb.pending.is_empty() && app.wb.response.is_some()
            });
            println!("{mb} MB JSON response: peak {peak} MiB, then {} MiB", rss());
            h.state_mut().wb.response = None;
            h.step();
        }

        // SSE: 20 000 events of 50 KB, 1 GB in all.
        let event = format!("data: {}\n\n", "x".repeat(50 * 1024));
        let url = serve(
            "content-type: text/event-stream\r\n",
            ("", event, 20_000, ""),
        );
        {
            let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
            (d.method, d.url) = ("SSE".into(), url);
        }
        h.step();
        h.get_by_label("Connect").click();
        let peak = settle(&mut h, &|app| {
            app.wb.stream.as_ref().is_some_and(|s| !s.live)
        });
        let kept = h.state().wb.stream.as_ref().unwrap().events().len();
        println!(
            "1 GB of SSE events: peak {peak} MiB, then {} MiB ({kept} events kept)",
            rss()
        );

        // Load test: 50 VUs for 3 s against a 4 MB body, each answer written as it goes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let chunk = [b'x'; 64 * 1024];
                    while s.read(&mut [0; 8192]).is_ok_and(|n| n > 0) {
                        let head = "HTTP/1.1 200 OK\r\ncontent-length: 4194304\r\n\r\n";
                        if s.write_all(head.as_bytes()).is_err() {
                            return;
                        }
                        for _ in 0..64 {
                            if s.write_all(&chunk).is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        let stats = Arc::new(std::sync::Mutex::new(
            apitool_core::loadtest::Stats::default(),
        ));
        let net = crate::net::Network {
            proxy: crate::net::ProxyMode::None,
            ..Default::default()
        };
        let rt = &h.state().wb.rt;
        let client = rt.block_on(crate::net::build_client(net)).unwrap();
        let req = Request {
            url: format!("http://{addr}/"),
            ..Default::default()
        };
        let run =
            apitool_core::loadtest::run(client, req, 50, Duration::from_secs(3), stats.clone());
        let task = rt.spawn(run);
        let mut peak = rss();
        while !task.is_finished() {
            peak = peak.max(rss());
            std::thread::sleep(Duration::from_millis(10));
        }
        let count = stats.lock().unwrap().count;
        println!(
            "load test, 50 VUs × 4 MB: peak {peak} MiB, then {} MiB ({count} requests)",
            rss()
        );

        // A 10 MB JSON request body (pasted, imported) shown in the body editor.
        {
            let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
            d.method = "POST".into();
            d.body = Body::Json {
                text: object.repeat(10 * 1024 * 1024 / object.len()),
            };
        }
        h.state_mut().wb.req_tab = ReqTab::Body;
        let mut peak = rss();
        for _ in 0..10 {
            h.step();
            peak = peak.max(rss());
        }
        println!(
            "10 MB JSON body in the editor: peak {peak} MiB, then {} MiB",
            rss()
        );

        // The same 10 MB pasted into an empty body editor.
        let pasted = match &mut h.state_mut().wb.open.as_mut().unwrap().draft.body {
            Body::Json { text } => std::mem::take(text),
            _ => unreachable!(),
        };
        h.step();
        h.ctx.memory_mut(|m| m.request_focus(egui::Id::new("body")));
        h.step();
        h.event(egui::Event::Paste(pasted));
        let mut peak = rss();
        for _ in 0..10 {
            h.step();
            peak = peak.max(rss());
        }
        println!(
            "10 MB pasted into the body editor: peak {peak} MiB, then {} MiB",
            rss()
        );

        // A 12-megapixel photo as a JPEG response, previewed.
        let photo = image::RgbImage::from_fn(4000, 3000, |x, y| {
            image::Rgb([(x ^ y) as u8, (x * y) as u8, (x + y) as u8])
        });
        let mut jpeg = Vec::new();
        (photo.write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        ))
        .unwrap();
        drop(photo);
        let size = jpeg.len();
        h.state_mut().wb.response = None;
        h.state_mut().wb.resp_tab = RespTab::Body;
        // The SSE run above left a stream view in place of the response.
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GET".into();
        for _ in 0..5 {
            h.step();
        }
        let before = rss();
        h.state_mut().wb.response = Some(Shown {
            result: Ok(into_view(http::Response {
                status: 200,
                reason: "OK".into(),
                version: "HTTP/1.1".into(),
                elapsed: Duration::ZERO,
                headers: vec![("content-type".into(), "image/jpeg".into())],
                body: String::new(),
                bytes: Some(jpeg),
                truncated: false,
                sent: Default::default(),
            })),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        let peak = settle(&mut h, &|_| true);
        let shown = h
            .state()
            .wb
            .response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert!(
            matches!(shown.image, Some(Ok((_, [4000, 3000])))),
            "decoded"
        );
        println!(
            "{:.1} MB 4000 × 3000 JPEG previewed: from {before} MiB, peak {peak} MiB, then {} MiB",
            mb(size),
            rss()
        );

        // A script that kept a 50 MB response in a variable: what does each frame cost?
        h.state_mut().wb.response = None;
        let frames = |h: &mut Harness<'_, App>| {
            let (start, mut peak) = (Instant::now(), rss());
            for _ in 0..30 {
                h.step();
                peak = peak.max(rss());
            }
            (start.elapsed() / 30, peak)
        };
        let (without, _) = frames(&mut h);
        h.state_mut()
            .wb
            .vars
            .insert("big".into(), "x".repeat(50 << 20));
        let before = rss();
        let (with, peak) = frames(&mut h);
        println!(
            "50 MB variable: {:?} per frame (was {without:?}), from {before} MiB, peak {peak} MiB",
            with
        );
    }

    /// The port set is where the next start listens, kept for the workspace, so an app's
    /// proxy setting holds; taken, the capture listens on another and says so.
    #[test]
    fn the_capture_listens_on_the_port_set_or_says_it_could_not() {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut h = harness(workspace("capture-port"));
        h.run();
        // Kept for the workspace: the pane opens with it.
        h.state().wb.ws.save_capture_port(port).unwrap();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Start capturing").click();
        h.run();
        let at = h.state_mut().wb.capturing().expect("listening");
        assert_eq!(at.port(), port);
        // Told apart in the footer: the system's traffic comes here, not only the apps set to.
        let footer = format!("Capturing on {at}");
        assert!(h.query_by_label(&footer).is_some());
        h.state_mut().wb.capture.as_mut().unwrap().system = true;
        h.run();
        assert!(
            h.query_by_label(&format!("{footer}, as the system proxy"))
                .is_some()
        );
        h.state_mut().wb.capture.as_mut().unwrap().system = false;
        h.get_by_label("Stop").click();
        h.run();

        // Taken by another app: an app set to it would miss everything, so it's said.
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        h.state_mut().wb.capture.as_mut().unwrap().port = port;
        h.get_by_label("Start capturing").click();
        h.run();
        let at = h.state_mut().wb.capturing().expect("listening elsewhere");
        assert_ne!(at.port(), port);
        let said = format!("Port {port} is taken: capturing on {} instead", at.port());
        assert_eq!(h.state().wb.status, said);
        drop(taken);
    }

    /// Without settling: a live stream's spinner keeps repainting, which `run` rejects.
    /// What an app sends through the capture proxy shows as a row; picked, it shows whole,
    /// and opens as a request that resends it, the answer kept as its example. The
    /// capture saves as a HAR for other tools.
    #[test]
    fn a_captured_exchange_opens_as_a_request_and_saves_as_har() {
        use std::io::{Read, Write};
        let server = crate::http::tests::serve(|_| ("200 OK".into(), r#"{"id":7}"#.into()));
        let mut h = harness(workspace("capture"));
        h.run();
        h.get_by_label("Capture").click();
        h.run();
        h.get_by_label("Start capturing").click();
        h.run();
        let proxy = h.state_mut().wb.capturing().expect("listening");
        let url = format!("http://{server}/items/7");
        let mut app = std::net::TcpStream::connect(proxy).unwrap();
        write!(
            app,
            "GET {url} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        app.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with(r#"{"id":7}"#), "{answer}");
        wait_live(&mut h, |app| {
            let flows = &app.wb.capture.as_ref().unwrap().flows;
            flows.with(|l| l.iter().any(|f| f.elapsed.is_some()))
        });
        let filter = |h: &mut Harness<'_, App>, text: &str| {
            h.state_mut().wb.capture.as_mut().unwrap().filter = text.into();
            h.run();
        };
        filter(&mut h, "POST");
        assert!(
            h.query_by_label(&url).is_none(),
            "a method narrows to its own"
        );
        filter(&mut h, "items/7");
        h.get_by_label(&url).click();
        h.run();
        shot(&mut h, "t-capture");
        let whole = (h.get_all_by_role(Role::Label))
            .filter_map(|n| n.value())
            .any(|v| v.contains("200") && v.ends_with("{\"id\":7}\n"));
        assert!(whole, "the picked flow, whole");
        h.get_by_label("Hex").click();
        h.run();
        let hex = (h.get_all_by_role(Role::Label))
            .filter_map(|n| n.value())
            .any(|v| v.contains("7b 22 69 64 22 3a 37 7d") && v.contains("|{\"id\":7}|"));
        assert!(hex, "the bodies as a hex dump");
        h.get_by_label("Open as request").click();
        h.run();
        button(&h, "Create").click();
        h.run();
        assert!(
            !h.state().wb.capture_shown,
            "the new request shows, not the capture"
        );
        let saved = draft(&h);
        assert_eq!((saved.method.as_str(), saved.url.as_str()), ("GET", &*url));
        let example = saved.examples.first().expect("the answer as an example");
        assert_eq!(
            (example.status, example.body.as_str()),
            (200, r#"{"id":7}"#)
        );

        let to = std::env::temp_dir().join(format!("apitool-capture-{}.har", std::process::id()));
        h.state_mut().wb.export_capture(&to);
        let har: serde_json::Value = serde_json::from_slice(&std::fs::read(&to).unwrap()).unwrap();
        let _ = std::fs::remove_file(&to);
        assert_eq!(har["log"]["entries"][0]["request"]["url"], *url);
    }

    /// Decrypt HTTPS hands the proxy a CA made once and kept in the workspace, its key
    /// sealed where the OS can: ticked again after the pane was closed, it's the same CA,
    /// so apps that trust it go on doing so.
    #[test]
    fn decrypting_keeps_one_ca_in_the_workspace() {
        let mut h = harness(workspace("capture-ca"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        let ca = |h: &Harness<'_, App>| {
            let view = h.state().wb.capture.as_ref().unwrap();
            let ca = view.controls.decrypt.lock().unwrap().clone();
            ca.map(|ca| ca.pem().to_owned())
        };
        let tick = |h: &mut Harness<'_, App>| {
            h.get_by_label("Decrypt HTTPS").click();
            h.run();
        };
        tick(&mut h);
        let first = ca(&h).expect("decrypting");
        assert!(first.starts_with("-----BEGIN CERTIFICATE-----"));
        tick(&mut h);
        assert_eq!(ca(&h), None, "unticked, tunnels pass untouched");
        h.state_mut().wb.capture = None;
        h.run();
        tick(&mut h);
        assert_eq!(ca(&h), Some(first));
        let kept = h.state().wb.ws.load_capture_ca();
        let sealed = cfg!(any(windows, target_os = "macos"));
        assert_eq!(kept.contains("PRIVATE KEY"), !sealed, "{kept}");
    }

    /// A key that may have got out is retired with two clicks, not one: the new CA is kept
    /// in the workspace and decrypts from then on, and the guide stops naming the file the
    /// old one was exported to.
    #[test]
    fn making_a_new_ca_replaces_the_kept_one_once_confirmed() {
        let mut h = harness(workspace("capture-renew"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Decrypt HTTPS").click();
        h.run();
        let ca = |h: &Harness<'_, App>| {
            let view = h.state().wb.capture.as_ref().unwrap();
            let ca = view.controls.decrypt.lock().unwrap().clone();
            ca.unwrap().pem().to_owned()
        };
        let old = ca(&h);
        h.state_mut().wb.capture.as_mut().unwrap().ca_file = Some("old.crt".into());
        h.get_by_label("Trusting apitool's CA").click();
        h.run();
        h.get_by_label("Make a new CA").click();
        h.run();
        assert_eq!(ca(&h), old, "a click only asks");
        assert!(matches!(
            h.state().wb.dialog,
            Some(Dialog::Confirm(Doomed::Ca))
        ));
        button(&h, "Replace the CA").click();
        h.run();
        let new = ca(&h);
        assert_ne!(new, old);
        assert_eq!(h.state().wb.capture.as_ref().unwrap().ca_file, None);
        assert!(h.query_by_label_contains("This is a new CA").is_some());
        assert_eq!(
            h.state().wb.capture_ca().unwrap().pem(),
            new,
            "kept in the workspace"
        );
    }

    /// A CA left trusted after the capture is done lets whoever has its key read that
    /// machine's HTTPS: every tab that puts it somewhere says how to take it out again.
    #[test]
    fn every_trust_tab_says_how_to_take_it_back() {
        for windows in [false, true] {
            for tab in 0..6 {
                let steps = trust_steps(tab, "ca.crt", 9090, "192.168.1.5", windows);
                assert!(
                    steps.iter().any(|(text, _)| text.starts_with("To take")),
                    "tab {tab}: {steps:#?}"
                );
            }
        }
        let windows: Vec<_> = (trust_steps(1, "ca.crt", 9090, "", true).into_iter())
            .filter_map(|(_, code)| code)
            .collect();
        // Double-clicked and left to Windows, it lands under Intermediate.
        assert!(
            windows.iter().any(|c| c.contains("-delstore CA ")),
            "{windows:?}"
        );
    }

    /// The guide shows only while decrypting, opens on this system's tab, names the file the
    /// CA was exported to, and copies a command with a click.
    #[test]
    fn the_trust_guide_shows_while_decrypting_with_the_exported_file() {
        let mut h = harness(workspace("capture-trust"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        assert!(h.query_by_label("Trusting apitool's CA").is_none());
        h.get_by_label("Decrypt HTTPS").click();
        h.run();
        let file = std::env::temp_dir()
            .join("exported-ca.crt")
            .display()
            .to_string();
        h.state_mut().wb.capture.as_mut().unwrap().ca_file = Some(file.clone());
        h.get_by_label("Trusting apitool's CA").click();
        h.run();
        shot(&mut h, "t-capture-trust");
        let ours = match () {
            _ if cfg!(windows) => "certutil -user -addstore Root",
            _ if cfg!(target_os = "macos") => "security add-trusted-cert",
            // Not the way back, which runs update-ca-certificates too.
            _ => "sudo cp ",
        };
        assert!(
            h.query_by_label_contains(ours).is_some(),
            "this system's tab"
        );
        // Linux's tab names it in each command that adds it.
        let quoted = format!("\"{file}\"");
        assert!(h.query_all_by_label_contains(&quoted).next().is_some());
        h.get_by_label("Firefox").click();
        h.run();
        // The setting's own block; the way back names it too.
        assert!(
            h.query_by_label("security.enterprise_roots.enabled")
                .is_some()
        );
        assert!(h.query_by_label_contains(ours).is_none());
        h.query_all_by_label("Copy").next().unwrap().click();
        // The frame that handles the click is the one whose output carries the copy.
        let copied = (0..4).find_map(|_| {
            h.step();
            (h.output().platform_output.commands.iter()).find_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
        });
        assert_eq!(copied.as_deref(), Some("security.enterprise_roots.enabled"));
        assert_eq!(h.state().wb.status, "Copied the command");
        h.get_by_label("Decrypt HTTPS").click();
        h.run();
        assert!(
            h.query_by_label("Trusting apitool's CA").is_none(),
            "gone with decrypting"
        );
    }

    /// The system proxy pointed at the capture goes back as it was at the next start after
    /// a kill, on Stop and on closing the capture: never left at a proxy that's gone. With
    /// no network service saved nothing is run, so the machine's settings stay untouched;
    /// the checkbox is never clicked, which would point them here for real.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_system_proxy_goes_back_at_start_on_stop_and_on_close() {
        let ws = workspace("sysproxy");
        ws.save_system_proxy("[]").unwrap();
        let mut h = harness(ws);
        let kept = |h: &Harness<'_, App>| h.state().wb.ws.load_system_proxy();
        assert_eq!(kept(&h), "", "left by a kill: put back at start");
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        let pointed = |h: &mut Harness<'_, App>| {
            h.get_by_label("Start capturing").click();
            h.run();
            h.state().wb.ws.save_system_proxy("[]").unwrap();
            h.state_mut().wb.capture.as_mut().unwrap().system = true;
            h.run();
        };
        pointed(&mut h);
        h.get_by_label("Stop").click();
        h.run();
        assert_eq!(kept(&h), "", "put back on Stop");
        assert!(!h.state().wb.capture.as_ref().unwrap().system);
        pointed(&mut h);
        h.get_by_label("Close the capture").click();
        h.run();
        assert_eq!(kept(&h), "", "put back on closing the capture");
    }

    /// A long message scrolls inside the compose box instead of pushing the log out of
    /// sight, and JSON there is laid out or put on one line with a click.
    #[test]
    fn a_long_message_scrolls_in_its_box_and_json_is_minified() {
        let ws = workspace("compose-long");
        let path = ws.create_request(&ws.collections(), "socket").unwrap();
        let req = Request {
            method: "WS".into(),
            url: "ws://127.0.0.1:9/".into(),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().wb.activate(path, true);
        h.run();
        let items: Vec<_> = (0..200).map(|i| format!("{{\"n\": {i}}}")).collect();
        let pretty = http::pretty_json(&format!("[{}]", items.join(","))).unwrap();
        h.state_mut().wb.compose.text = pretty.clone();
        h.run();
        // A few lines, not all the room there is: below it, once connected, is the log.
        let grown = h.get_by_label("Minify").rect().top() - h.get_by_label("Send").rect().top();
        assert!(grown < 100.0, "the box grew {grown}px");
        h.get_by_label("Minify").click();
        h.run();
        let one = format!("[{}]", items.join(",")).replace(": ", ":");
        assert_eq!(h.state().wb.compose.text, one);
        h.get_by_label("Beautify").click();
        h.run();
        assert_eq!(h.state().wb.compose.text, pretty);
    }

    /// A JSON body is put on one line with a click, as Beautify lays it out.
    #[test]
    fn a_json_body_is_minified() {
        let mut h = with_request("json-minify");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "POST".into();
        d.body = Body::Json {
            text: "{\n  \"a\": [1, 2]\n}".into(),
        };
        h.state_mut().wb.req_tab = ReqTab::Body;
        h.run();
        h.get_by_label("Minify").click();
        h.run();
        let Body::Json { text } = &draft(&h).body else {
            panic!("not JSON")
        };
        assert_eq!(text, r#"{"a":[1,2]}"#);
    }

    /// Other devices let in, the capture listens on every interface: it answers at this
    /// machine's network address too, while apps here still set 127.0.0.1. The choice is
    /// kept in the workspace.
    #[test]
    fn other_devices_reach_the_capture_once_let_in() {
        use std::io::{Read, Write};
        let mut h = harness(workspace("capture-open"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Other devices too").click();
        h.run();
        assert!(h.state().wb.ws.load_capture_open());
        h.get_by_label("Start capturing").click();
        h.run();
        let here = h.state_mut().wb.capturing().expect("listening");
        assert!(here.ip().is_loopback(), "{here}");
        shot(&mut h, "t-capture-open");
        let lan = crate::capture::lan_ip().expect("a network address");
        assert!(!lan.is_loopback() && !lan.is_unspecified(), "{lan}");
        let mut device = std::net::TcpStream::connect((lan, here.port())).unwrap();
        write!(
            device,
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        device.read_to_string(&mut answer).unwrap();
        assert!(answer.contains("apitool's capture proxy"), "{answer}");
        h.get_by_label("Stop").click();
        h.run();
        h.state_mut().wb.capture = None;
        h.run();
        assert!(h.state().wb.capture.as_ref().unwrap().open, "kept");
    }

    /// The Connections view lists what the OS has open, by process, this one's listener
    /// among them; the filter narrows it to an address.
    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn the_connections_view_lists_this_process_sockets() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut h = harness(workspace("conns"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Connections").click();
        h.state_mut().wb.capture.as_mut().unwrap().filter = addr.clone();
        // Stepped: the spinner redraws until the listing is in.
        for _ in 0..1500 {
            h.step();
            if h.state().wb.capture.as_ref().unwrap().conns.list.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run();
        shot(&mut h, "t-capture-conns");
        let row = h.get_by_label_contains(&addr);
        let row = row.value().unwrap_or_default();
        let pid = std::process::id().to_string();
        assert!(row.starts_with("apitool") && row.contains(&pid), "{row}");
        assert!(row.contains("LISTEN"), "{row}");
        assert_eq!(
            h.query_all_by_label_contains("  TCP  ").count(),
            1,
            "filtered"
        );
    }

    /// An exchange held at a breakpoint shows atop the capture pane as text to edit:
    /// Continue sends what the text says, Abort answers the app with a 502.
    #[test]
    fn a_held_exchange_goes_on_as_edited_or_is_aborted_from_the_pane() {
        use std::io::{Read, Write};
        let server = crate::http::tests::serve(|req| ("200 OK".into(), req.to_owned()));
        let ws = workspace("capture-breakpoint");
        let rule =
            r#"[{"on":true,"url":"/held","act":{"Breakpoint":{"request":true,"response":false}}}]"#;
        ws.save_capture_rules(rule).unwrap();
        let mut h = harness(ws);
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Start capturing").click();
        h.run();
        let proxy = h.state_mut().wb.capturing().expect("listening");
        let send = || {
            std::thread::spawn(move || {
                let mut app = std::net::TcpStream::connect(proxy).unwrap();
                let url = format!("http://{server}/held");
                let head = format!("Host: {server}\r\nConnection: close");
                write!(app, "GET {url} HTTP/1.1\r\n{head}\r\n\r\n").unwrap();
                let mut answer = String::new();
                app.read_to_string(&mut answer).unwrap();
                answer
            })
        };
        // Long enough for the firewall here, which holds a new binary's first connections.
        let shown = |h: &mut Harness<'_, App>| {
            for _ in 0..3000 {
                h.run();
                if h.query_by_label("Continue").is_some() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("nothing held");
        };

        let app = send();
        shown(&mut h);
        shot(&mut h, "t-capture-paused");
        {
            let view = h.state().wb.capture.as_ref().unwrap();
            let held = &mut view.controls.paused.lock().unwrap()[0];
            held.text = held.text.replacen("/held", "/edited", 1);
        }
        h.get_by_label("Continue").click();
        h.run();
        assert!(h.query_by_label("Continue").is_none(), "let go");
        let answer = app.join().unwrap().to_lowercase();
        assert!(answer.contains("\r\n\r\nget /edited http/1.1"), "{answer}");
        // A GET goes on without a body, as the app sent it.
        assert!(!answer.contains("content-length: 0"), "{answer}");

        let app = send();
        shown(&mut h);
        h.get_by_label("Abort").click();
        h.run();
        assert!(h.query_by_label("Continue").is_none(), "dropped");
        let answer = app.join().unwrap();
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");

        // Stopped, what was held goes with the server.
        let app = send();
        shown(&mut h);
        h.get_by_label("Stop").click();
        h.run();
        assert!(
            h.query_by_label("Continue").is_none(),
            "gone with the server"
        );
        let _ = app.join();
    }

    /// A rule added in the pane applies to the next exchange and is kept in the workspace:
    /// closed and opened again, the pane has it.
    #[test]
    fn a_rule_from_the_pane_applies_and_is_kept() {
        use std::io::{Read, Write};
        let server = crate::http::tests::serve(|_| ("200 OK".into(), "real".into()));
        let file = std::env::temp_dir().join(format!("apitool-rule-{}.txt", std::process::id()));
        std::fs::write(&file, "mapped").unwrap();
        let mut h = harness(workspace("capture-rule"));
        h.run();
        h.state_mut().act(Action::Capture);
        h.run();
        h.get_by_label("Rules (0 on)").click();
        h.run();
        h.get_by_label("Add rule").click();
        h.run();
        // Told by its placeholder, which shows while it's empty: clicked, then typed in.
        fn by_hint<'h>(h: &'h Harness<'_, App>, hint: &str) -> egui_kittest::Node<'h> {
            let mut all = h.get_all_by_role(Role::TextInput);
            all.find(|n| n.accesskit_node().placeholder() == Some(hint))
                .unwrap()
        }
        let fill = |h: &mut Harness<'_, App>, hint: &str, text: &str| {
            by_hint(h, hint).click();
            h.run();
            by_hint(h, hint).type_text(text);
            h.run();
        };
        fill(&mut h, "URL, * for any part", "/items");
        fill(&mut h, "File to answer with", &file.display().to_string());
        shot(&mut h, "t-capture-rules");
        h.get_by_label("Start capturing").click();
        h.run();
        let proxy = h.state_mut().wb.capturing().expect("listening");
        let mut app = std::net::TcpStream::connect(proxy).unwrap();
        let url = format!("http://{server}/items/1");
        write!(
            app,
            "GET {url} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        app.read_to_string(&mut answer).unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(answer.ends_with("\r\n\r\nmapped"), "{answer}");
        // Picked, the flow says which rule answered it.
        wait_live(&mut h, |app| {
            let flows = &app.wb.capture.as_ref().unwrap().flows;
            flows.with(|l| l.iter().any(|f| f.elapsed.is_some()))
        });
        h.get_by_label(&url).click();
        h.run();
        let note = tf("Map Local: answered from {}", &[&file.display()]);
        let told = (h.get_all_by_role(Role::Label))
            .filter_map(|n| n.value())
            .any(|v| v.contains(&format!("# {note}")));
        assert!(told, "{note}");

        h.state_mut().wb.capture = None;
        h.run();
        h.get_by_label("Rules (1 on)");
        let kept: Vec<crate::capture::Rule> =
            serde_json::from_str(&h.state().wb.ws.load_capture_rules()).unwrap();
        assert_eq!(kept[0].url, "/items");
    }

    fn wait_live(h: &mut Harness<'_, App>, done: impl Fn(&App) -> bool) {
        for _ in 0..200 {
            h.step();
            if done(h.state()) {
                // Sessions write their events from another thread: what's awaited may
                // have arrived after this frame was drawn (e.g. in the frame that
                // connected, before the panel showed Send), so draw one that sees it.
                h.step();
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let app = h.state();
        // A session's events say how far it got: without them a timeout on another
        // platform's runner (Windows, v0.163.0) left only guesses.
        let events = app.wb.stream.as_ref().map(|s| s.events());
        panic!(
            "timed out waiting for the app; status {:?}, open {:?}, pending {}, stream {events:?}",
            app.wb.status,
            app.wb.open.as_ref().map(|o| (&o.path, &o.draft.url)),
            app.wb.pending.len()
        );
    }

    /// A path field with its file button takes one row: laid out right to left on its own,
    /// it took all the height left and pushed what follows to the bottom.
    #[test]
    fn a_file_field_takes_one_row() {
        let mut h = harness(workspace("file-field"));
        (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, SettingsTab::Network);
        h.run();
        let field = |h: &Harness<'_, App>, hint: &str| {
            let mut fields = h.get_all_by_role(Role::TextInput);
            let n = fields.find(|n| n.accesskit_node().placeholder() == Some(hint));
            n.unwrap().rect()
        };
        let ca = field(&h, "Extra CA bundle (PEM file path)");
        let cert = field(&h, "Client certificate (.pem with key, or .pfx / .p12)");
        assert!(cert.top() - ca.bottom() < 40.0, "{ca:?} then {cert:?}");
    }

    /// Settings opens from the status bar, a change shows at once, and it's still there
    /// after a restart.
    #[test]
    fn settings_apply_at_once_and_are_kept() {
        let ws = workspace("settings");
        ws.create_request(&ws.collections(), "r").unwrap();
        let mut h = harness(ws.clone());
        h.run();
        h.get_by_label("r").click();
        h.run();
        h.get_by_label("App settings").click();
        h.run();
        h.get_by_label("Light").click();
        h.run();
        let theme = |h: &Harness<'_, App>| h.ctx.options(|o| o.theme_preference);
        assert_eq!(theme(&h), egui::ThemePreference::Light);
        shot(&mut h, "80-settings");
        // The log's level too, from a menu that names what the default is.
        let level = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("Info");
        h.get(level).click();
        h.run();
        h.get_by_label("Debug").click();
        h.run();
        assert_eq!(h.state().wb.log_level, crate::logfile::Level::Debug);
        h.get_by_label("Close").click();
        h.run();
        assert!(!h.state().wb.settings);
        shot(&mut h, "81-light");
        drop(h);
        let mut h = harness(ws);
        h.run();
        assert_eq!(theme(&h), egui::ThemePreference::Light);
        assert_eq!(h.state().wb.log_level, crate::logfile::Level::Debug);
    }

    /// Choosing 繁體中文 translates what's on screen at once, not after a restart, and the
    /// choice is kept.
    #[test]
    fn the_language_switches_at_once_and_is_kept() {
        let ws = workspace("language");
        ws.create_request(&ws.collections(), "r").unwrap();
        let mut h = harness(ws.clone());
        h.run();
        h.get_by_label("r").click();
        h.run();
        h.get_by_label("Send");
        h.get_by_label("App settings").click();
        h.run();
        h.get_by_label("繁體中文").click();
        h.run();
        h.get_by_label("語言");
        h.get_by_label("關閉").click();
        h.run();
        h.get_by_label("傳送");
        assert!(h.query_by_label("Send").is_none());
        shot(&mut h, "82-zh-tw");
        drop(h);
        // The request reopens with its tab.
        let mut h = harness(ws);
        h.run();
        h.get_by_label("傳送");
    }

    /// Every text the last frame painted: its string, where it was drawn and the clip it was
    /// drawn under. What a screenshot would show, without needing a GPU.
    fn painted_texts<S>(h: &Harness<'_, S>) -> Vec<(String, egui::Rect, egui::Rect)> {
        fn walk(
            shape: &egui::Shape,
            clip: egui::Rect,
            out: &mut Vec<(String, egui::Rect, egui::Rect)>,
        ) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
                egui::Shape::Text(t) => {
                    let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                    out.push((t.galley.text().to_owned(), rect, clip));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for c in &h.output().shapes {
            walk(&c.shape, c.clip_rect, &mut out);
        }
        out
    }

    /// The texts the last frame painted over a text painted before them, as "later over
    /// earlier": two lines printed on top of each other. A text under something opaque
    /// painted in between (a menu, a dialog, a panel) doesn't count: it isn't seen.
    fn texts_over_texts<S>(h: &Harness<'_, S>) -> Vec<String> {
        enum Painted {
            Text(String, egui::Rect),
            Cover(egui::Rect),
        }
        fn walk(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<Painted>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
                egui::Shape::Text(t) => {
                    for row in &t.galley.rows {
                        // The ink, not the line's box: the boxes of neighbours may touch.
                        let at = row.pos.to_vec2() + t.pos.to_vec2();
                        let ink = row.visuals.mesh_bounds.translate(at).intersect(clip);
                        if ink.is_positive() {
                            out.push(Painted::Text(row.text(), ink));
                        }
                    }
                }
                egui::Shape::Rect(r) if r.fill.is_opaque() => {
                    out.push(Painted::Cover(r.rect.intersect(clip)));
                }
                _ => {}
            }
        }
        let mut painted = Vec::new();
        for c in &h.output().shapes {
            walk(&c.shape, c.clip_rect, &mut painted);
        }
        let mut found = Vec::new();
        for (j, later) in painted.iter().enumerate() {
            let Painted::Text(text, rect) = later else {
                continue;
            };
            for (i, earlier) in painted[..j].iter().enumerate() {
                let Painted::Text(under, at) = earlier else {
                    continue;
                };
                let both = rect.intersect(*at);
                // More than the edges of two neighbours meeting.
                if both.width() < 3.0 || both.height() < 3.0 {
                    continue;
                }
                let covers = |p: &Painted| matches!(p, Painted::Cover(c) if c.contains_rect(both));
                if !painted[i + 1..j].iter().any(covers) {
                    found.push(format!("{text:?} over {under:?} at {both:?}"));
                }
            }
        }
        found
    }

    /// The lines of text the last frame painted that are cut off at the right: part of
    /// one in view and the rest past the edge of what it was painted under. Not what
    /// scrolls sideways by design: monospace (code, bodies, logs) and the one line of a
    /// text field.
    fn texts_cut_off<S>(h: &Harness<'_, S>) -> Vec<String> {
        fn walk(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
                egui::Shape::Text(t) => {
                    let mono = (t.galley.job.sections.first())
                        .is_some_and(|s| s.format.font_id.family == egui::FontFamily::Monospace);
                    // A field's clip is its own line.
                    if mono || clip.height() < 40.0 {
                        return;
                    }
                    for row in &t.galley.rows {
                        let at = row.pos.to_vec2() + t.pos.to_vec2();
                        let ink = row.visuals.mesh_bounds.translate(at);
                        let seen = ink.intersect(clip);
                        if seen.is_positive()
                            && seen.width() >= 3.0
                            && ink.right() > clip.right() + 3.0
                        {
                            out.push(format!("{:?} cut at x {}", row.text(), clip.right()));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        for c in &h.output().shapes {
            walk(&c.shape, c.clip_rect, &mut found);
        }
        found
    }

    /// The controls the last frame laid out past the window's right edge, wholly or in
    /// part: out of reach, with nothing that scrolls to them.
    fn controls_past_the_edge<S>(h: &Harness<'_, S>) -> Vec<String> {
        let edge = h.ctx.content_rect().right();
        let roles = [
            Role::Button,
            Role::CheckBox,
            Role::RadioButton,
            Role::ComboBox,
            Role::Link,
            Role::TextInput,
            Role::SpinButton,
        ];
        let mut found = Vec::new();
        for role in roles {
            for node in h.query_all_by_role(role) {
                let at = node.rect();
                if at.right() > edge + 1.0 {
                    let name = node.accesskit_node().label().unwrap_or_default();
                    found.push(format!(
                        "{role:?} {name:?} at x {}..{}",
                        at.left(),
                        at.right()
                    ));
                }
            }
        }
        found
    }

    /// The colour the last frame painted `text` in, if it did.
    fn painted_color<S>(h: &Harness<'_, S>, text: &str) -> Option<Color32> {
        fn walk(shape: &egui::Shape, text: &str) -> Option<Color32> {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| walk(s, text)),
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.galley.job.sections.first()?.format.color)
                }
                _ => None,
            }
        }
        h.output().shapes.iter().find_map(|c| walk(&c.shape, text))
    }

    /// The circles the last frame painted in `color`.
    fn painted_dots<S>(h: &Harness<'_, S>, color: Color32) -> Vec<egui::Pos2> {
        fn walk(shape: &egui::Shape, color: Color32, out: &mut Vec<egui::Pos2>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, color, out)),
                egui::Shape::Circle(c) if c.fill == color => out.push(c.center),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for c in &h.output().shapes {
            walk(&c.shape, color, &mut out);
        }
        out
    }

    /// 0.163.1 feedback: 「游標移到某些字 或是字的icon上 看起來字會移動」. A choice that
    /// isn't the picked one was laid out a frame's stroke smaller on each side than a
    /// hovered or picked one: pointing at it moved its text, and what came after it in
    /// the row.
    #[test]
    fn regression_fb20261125a_pointing_at_a_choice_moves_nothing() {
        let mut h = Harness::new_ui(|ui| {
            ui.horizontal(|ui| {
                let _ = selectable_label(ui, false, "Body");
                method_item(ui, "NATS", false);
                ui.label("after");
            });
        });
        crate::appearance::apply(&h.ctx, &Appearance::default()).unwrap();
        h.run();
        let at = |h: &Harness<'_>, text: &str| {
            let texts = painted_texts(h);
            texts.iter().find(|(s, ..)| s == text).unwrap().1
        };
        let before = ["Body", "NATS", "after"].map(|text| at(&h, text));
        for choice in ["Body", "NATS"] {
            h.get_by_label(choice).hover();
            h.run();
            let now = ["Body", "NATS", "after"].map(|text| at(&h, text));
            assert_eq!(now, before, "pointing at {choice}");
        }
    }

    /// 0.163.2 feedback: 「游標在程式畫面上移動 cpu會飆很高」. eframe draws every frame it
    /// runs and runs one for every pointer move; on the VDI the renderer is the CPU (WARP),
    /// so the whole window was rasterised again for each, on every core, for as long as
    /// the pointer moved (Windows VM: 28 frames a second, 1.7 cores). A frame that comes
    /// to the picture already in the window is no longer drawn; one that changes it, a
    /// row's hover, still is, on the frame the pointer gets there.
    #[test]
    fn regression_fb20261126a_a_pointer_moving_over_nothing_draws_nothing() {
        let mut h = with_request("pointer-draws");
        // What eframe asks after each frame, and draws on a yes; with it, whether the
        // frame came to other shapes than the one before. Now and then one does with the
        // pointer over nothing: the status bar's memory figure turns over.
        let mut last = Vec::new();
        let mut frame = |h: &mut Harness<'_, App>| {
            let out = h.output();
            let changed = out.shapes != last;
            last.clone_from(&out.shapes);
            let primitives = h.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
            let ctx = h.ctx.clone();
            let paint = eframe::App::wants_paint(h.state_mut(), &ctx, &primitives, false, false);
            let drawn = !matches!(paint, eframe::Paint::Skip);
            (drawn, changed)
        };
        let move_to = |h: &mut Harness<'_, App>, at: egui::Pos2| {
            h.event(egui::Event::PointerMoved(at));
            h.step();
        };
        // The sidebar under its one row: nothing there answers to the pointer.
        let empty = egui::pos2(130.0, 600.0);
        move_to(&mut h, empty);
        h.run();
        frame(&mut h);
        let (mut same, mut needless) = (0, 0);
        for i in 0..40 {
            let (dx, dy) = ((i % 8) as f32 * 9.0, (i / 8) as f32 * 9.0);
            move_to(&mut h, empty + egui::vec2(dx, dy));
            let (drawn, changed) = frame(&mut h);
            same += usize::from(!changed);
            needless += usize::from(drawn && !changed);
        }
        assert!(same > 0, "no move of 40 left the window as it was");
        assert_eq!(
            needless, 0,
            "frames drawn in 40 moves of the pointer over an empty part of the window, \
             of the {same} that came to the picture already in it"
        );
        // The first "r" is the tree's; its tab is the other.
        let row = h.get_all_by_label("r").next().unwrap().rect().center();
        assert!(row.x < 260.0, "{row:?}");
        move_to(&mut h, row);
        // egui knows what is under the pointer from the frame before.
        let first = frame(&mut h).0;
        h.step();
        assert!(first || frame(&mut h).0, "the row's hover is drawn");
        h.run();
        frame(&mut h);
        move_to(&mut h, row + egui::vec2(2.0, 0.0));
        let (drawn, changed) = frame(&mut h);
        assert!(
            !drawn || changed,
            "and once: the pointer is still on the row"
        );
    }

    /// 0.163.2 feedback: 「在視窗不夠大的狀況下 點開nats 訊息 會發生重疊 其他可能也會」. The
    /// opened message's panel took all the height its pane had left, and the log, which
    /// a scroll area never lets be shorter than 64 px, was drawn on over it: the message
    /// and the log's lines on top of each other, neither to be read. With the height for
    /// one of them only, the message has it: it is what was asked for.
    #[test]
    fn regression_fb20261126b_an_opened_message_is_not_written_over_in_a_small_window() {
        for (w, t) in [(720.0, 480.0), (900.0, 560.0), (1100.0, 640.0)] {
            // In a window that size from its start, and in one made that size after: the
            // panes come with the heights they had.
            for shrunk in [false, true] {
                let name = format!("small-{w}-{shrunk}");
                let mut h = match shrunk {
                    false => with_request_sized(&name, [w, t]),
                    true => with_request(&name),
                };
                stream_with_a_message_open(&mut h, "NATS");
                if shrunk {
                    h.set_size(egui::vec2(w, t));
                    h.run_steps(3);
                }
                shot(&mut h, &format!("99-small-{w}-message-{shrunk}"));
                let over = texts_over_texts(&h);
                assert!(over.is_empty(), "{w}x{t}, shrunk {shrunk}: {over:#?}");
                // What it was opened for: three of its lines at least, to read.
                let read = (painted_texts(&h).iter())
                    .find(|(text, ..)| text.contains("\n") && text.contains(r#""sku": "A-3""#))
                    .map_or(0.0, |(_, rect, clip)| rect.intersect(*clip).height());
                assert!(
                    read >= 40.0,
                    "{w}x{t}, shrunk {shrunk}: {read} px of the message"
                );
            }
        }
    }

    /// The same feedback's 「其他可能也會」: every screen of the tour in the smallest
    /// window the app allows, and no text of any of them written over another, no line
    /// cut off at its pane's edge, no control past the window's.
    #[test]
    fn regression_fb20261126b_no_screen_of_the_smallest_window_writes_over_its_text() {
        let mut h = with_request_sized("small-tour", [720.0, 480.0]);
        let (mut over, mut cut, mut past) = (Vec::new(), Vec::new(), Vec::new());
        tour(&mut h, &mut |h, name| {
            shot(h, &format!("s-{name}"));
            let named = |found: Vec<String>| found.into_iter().map(move |o| format!("{name}: {o}"));
            over.extend(named(texts_over_texts(h)));
            cut.extend(named(texts_cut_off(h)));
            past.extend(named(controls_past_the_edge(h)));
        });
        assert!(over.is_empty(), "{over:#?}");
        assert!(cut.is_empty(), "{cut:#?}");
        assert!(past.is_empty(), "{past:#?}");
    }

    /// The same feedback's 「其他可能也會」, the dialogs: in the smallest window the
    /// shortcut list was wider than the window and Settings taller, their edges outside
    /// it and Close with them. Each is inside the window now, its buttons there or
    /// scrolled to.
    #[test]
    fn regression_fb20261126b_a_dialog_is_inside_the_smallest_window() {
        let mut h = with_request_sized("small-dialogs", [720.0, 480.0]);
        let window = h.ctx.content_rect();
        let reached = |h: &mut Harness<'static, App>, what: &str, label: &str| {
            // The dialog's is the last: it is above everything else.
            h.get_all_by_label(label).last().unwrap().scroll_to_me();
            h.run();
            let at = h.get_all_by_label(label).last().unwrap().rect();
            assert!(window.contains_rect(at), "{what}: {label} at {at:?}");
        };
        h.state_mut().act(Action::Shortcuts);
        h.run();
        shot(&mut h, "99-small-shortcuts");
        // The upper one is the heading: the list's last row is the shortcut for this list.
        let named = h.get_all_by_label("Keyboard shortcuts").map(|n| n.rect());
        let heading = named.min_by(|a, b| a.top().total_cmp(&b.top())).unwrap();
        assert!(window.contains_rect(heading), "{heading:?}");
        reached(&mut h, "shortcuts", "Close");
        h.state_mut().wb.dialog = None;
        // The tallest of its tabs, which the others are then padded to.
        (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, SettingsTab::Network);
        h.run();
        let heading = h.get_all_by_label("Settings").last().unwrap().rect();
        assert!(window.contains_rect(heading), "{heading:?}");
        reached(&mut h, "settings", "Close");
        shot(&mut h, "99-small-settings");
        h.state_mut().wb.settings = false;
        // An environment of forty variables: its list is what gives way, not Save.
        h.state_mut().act(Action::Globals);
        h.run();
        h.state_mut().wb.env_editor.as_mut().unwrap().shared = (0..40)
            .map(|i| KeyValue::new(format!("key_{i}"), "value"))
            .collect();
        h.run();
        shot(&mut h, "99-small-env-editor");
        let save = h.get_all_by_label("Save").last().unwrap().rect();
        assert!(window.contains_rect(save), "{save:?}");
    }

    /// fb20261127a: 「視窗縮小後再放大，被壓小的窗格會停在壓小後的尺寸，要手動拖回」. A pane
    /// squeezed by a small window is as big as before when the window grows again, the
    /// sidebar at the width it was dragged to and the request at its default: dragged back
    /// by hand after every shrink otherwise.
    #[test]
    fn regression_fb20261127a_a_squeezed_pane_grows_back_with_the_window() {
        let big = egui::vec2(1200.0, 1000.0);
        let mut h = with_request_sized("grows-back", big.into());
        let size = |h: &Harness<'_, App>, id: &'static str| {
            egui::PanelState::load(&h.ctx, id.into()).unwrap().size()
        };
        let edge = size(&h, "sidebar").x;
        let to = egui::pos2(edge + 140.0, 400.0);
        h.drag_at(egui::pos2(edge, 400.0));
        h.run();
        h.hover_at(to);
        h.run();
        h.drop_at(to);
        h.run();
        h.run();
        let (sidebar, request) = (size(&h, "sidebar").x, size(&h, "request").y);
        assert!(sidebar > edge + 100.0, "dragged from {edge} to {sidebar}");
        h.set_size(egui::vec2(720.0, 480.0));
        h.run();
        h.run();
        let squeezed = (size(&h, "sidebar").x, size(&h, "request").y);
        assert!(
            squeezed.0 < sidebar - 100.0 && squeezed.1 < request - 100.0,
            "{squeezed:?}"
        );
        h.set_size(big);
        h.run();
        h.run();
        let after = (size(&h, "sidebar").x, size(&h, "request").y);
        let near = |a: f32, b: f32| (a - b).abs() < 1.0;
        assert!(
            near(after.0, sidebar) && near(after.1, request),
            "before {:?}, squeezed {squeezed:?}, after {after:?}",
            (sidebar, request)
        );
    }

    /// fb20261127b: 「480 高的視窗裡 Settings 是整個捲動（分頁列會捲走）；Cookies 清單滿的時候
    /// 也是整個對話框捲動」. In a short window only a dialog's body scrolls: scrolled as a
    /// whole, Settings' tabs went out of view on the way to the end of a tab, and Close was
    /// below the window until scrolled to.
    #[test]
    fn regression_fb20261127b_a_short_windows_dialog_scrolls_only_its_body() {
        let mut h = with_request_sized("dialog-body", [720.0, 480.0]);
        // With the margin every dialog keeps from the window's edges.
        let window = h.ctx.content_rect().shrink(DIALOG_MARGIN);
        // The dialog's is the last: it is above everything else.
        let inside = |h: &Harness<'_, App>, what: &str, labels: &[&str]| {
            for label in labels {
                let at = h.get_all_by_label(label).last().unwrap().rect();
                assert!(window.contains_rect(at), "{what}: {label} at {at:?}");
            }
        };
        (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, SettingsTab::Network);
        h.run();
        inside(&h, "settings", &["General", "Sync", "Apply", "Close"]);
        // The tab's last row, scrolled to: the tabs and the footer haven't moved.
        h.get_by_label("gzip").scroll_to_me();
        h.run();
        inside(
            &h,
            "settings, scrolled",
            &["gzip", "General", "Sync", "Close"],
        );
        shot(&mut h, "99-short-settings");
        h.state_mut().wb.settings = false;
        let url = reqwest::Url::parse("http://a.test/").unwrap();
        for i in 0..40 {
            h.state()
                .wb
                .cookies
                .set(&url, &format!("c{i:02}"), "1")
                .unwrap();
        }
        h.state_mut().wb.cookie_manager = true;
        h.run();
        inside(&h, "cookies", &["Cookies", "Close", "Clear all"]);
        h.get_by_label("c39=1").scroll_to_me();
        h.run();
        inside(&h, "cookies, scrolled", &["c39=1", "Cookies", "Close"]);
        shot(&mut h, "99-short-cookies");
    }

    /// Found with the same feedback: OAuth 2.0's four grants in a line were wider than
    /// the request's pane in a window 720 wide, Implicit past its edge. Two lines there,
    /// both above the row under them.
    #[test]
    fn the_oauth_grants_take_two_lines_in_a_narrow_pane() {
        let mut h = with_request_sized("grants", [720.0, 480.0]);
        let grant = model::Grant::AuthorizationCode;
        let auth = Auth::OAuth2(model::OAuth2 {
            grant,
            ..Default::default()
        });
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = auth;
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.run();
        let window = h.ctx.content_rect();
        let last = h.get_by_label("Implicit").rect();
        assert!(window.contains_rect(last), "{last:?}");
        assert!(last.top() > h.get_by_label("Password").rect().bottom());
        // The first field under them is the auth URL's.
        let fields = h.query_all_by_role(Role::TextInput).map(|n| n.rect());
        let under = fields.filter(|r| r.left() > last.left() - 200.0 && r.top() > last.top());
        let top = under.map(|r| r.top()).fold(f32::INFINITY, f32::min);
        assert!(
            top >= last.bottom(),
            "the row under them starts at {top}: {last:?}"
        );
    }

    /// Found with the same feedback: a stream one writes to keeps more of a short window
    /// for its log than a response gets, and the request it left small for that was as
    /// small under the tab opened next.
    #[test]
    fn a_streams_short_request_is_not_the_next_tabs() {
        let mut h = with_request_sized("own-size", [720.0, 480.0]);
        let request = |h: &Harness<'_, App>| {
            let state = egui::containers::panel::PanelState::load(&h.ctx, "request".into());
            state.unwrap().size().y
        };
        let before = request(&h);
        for method in ["NATS", "GET"] {
            h.state_mut().wb.open.as_mut().unwrap().draft.method = method.into();
            h.run();
        }
        assert_eq!(request(&h), before);
    }

    /// Found with the same feedback: the code or the variables opened beside the request
    /// in a window 720 wide left the request 60 px between them and the sidebar, its rows
    /// wrapped into a column. The sidebar gives way while one is open, and comes back.
    #[test]
    fn the_sidebar_gives_way_to_a_panel_beside_the_request_in_a_narrow_window() {
        let sidebar = |h: &Harness<'_, App>| h.query_all_by_label("Collections").count();
        for quick_look in [false, true] {
            let mut h = with_request_sized(&format!("crowded-{quick_look}"), [720.0, 480.0]);
            assert_eq!(sidebar(&h), 1);
            let open = |h: &mut Harness<'_, App>, on: bool| {
                match quick_look {
                    true => h.state_mut().wb.quick_look = on,
                    false => h.state_mut().wb.code = on,
                }
                h.run();
            };
            open(&mut h, true);
            assert_eq!(sidebar(&h), 0, "quick look {quick_look}: out of the way");
            // The URL bar is a row still: Send beside the URL, under the request's name.
            let send = h.get_by_label("Send").rect();
            assert!(send.top() < 120.0 && send.right() < 480.0, "{send:?}");
            open(&mut h, false);
            assert_eq!(sidebar(&h), 1, "quick look {quick_look}: and back");
        }
        // With the width for all three it stays.
        let mut h = with_request("roomy");
        h.state_mut().wb.code = true;
        h.run();
        assert_eq!(sidebar(&h), 1);
    }

    /// 0.163.1 feedback: 「長連線 connect 時 request類型下拉選單不能打開不能選也不能變更
    /// disconnect之後才可以」. Another kind of request picked under a live connection
    /// left the session of the old kind running behind the new one's tabs.
    #[test]
    fn regression_fb20261125c_the_method_is_fixed_while_connected() {
        let mut h = with_request("method-locked");
        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        d.method = "NATS".into();
        d.url = format!("nats://127.0.0.1:{}", crate::nats::tests::server());
        h.run();
        let locked = |h: &Harness<'_, App>| {
            let picker = egui_kittest::kittest::By::new()
                .role(Role::ComboBox)
                .value("NATS");
            h.get(picker).accesskit_node().is_disabled()
        };
        assert!(!locked(&h));
        h.get_by_label("Connect").click();
        wait(&mut h, |app| app.wb.stream.as_ref().is_some_and(|s| s.live));
        assert!(locked(&h));
        h.get_by_label("Disconnect").click();
        wait(&mut h, |app| {
            app.wb.stream.as_ref().is_some_and(|s| !s.live)
        });
        assert!(!locked(&h));
    }

    /// The name sat after the status code, leaving a gap where it belonged and cutting
    /// it short at the row's end.
    #[test]
    fn a_tree_row_shows_its_name_after_the_method_and_the_status_at_the_end() {
        let mut h = Harness::new_ui(|ui| {
            ui.set_width(240.0);
            for (name, status) in [("users", Some("200")), ("orders", None)] {
                let lead = |ui: &mut egui::Ui| {
                    method_badge(ui, "GET", 4);
                };
                let status = status.map(|s| (RichText::new(s).small(), "OK"));
                tree_row(ui, Path::new(name), name, false, lead, status);
            }
        });
        h.run();
        let texts = painted_texts(&h);
        let at = |name: &str| texts.iter().find(|(s, ..)| s == name).unwrap().1;
        // Where the name goes doesn't depend on whether a status follows it.
        assert_eq!(at("users").left(), at("orders").left());
        let status = h.get_by_label("200").rect();
        assert!(at("users").right() < status.left(), "{status:?}");
    }

    /// The request's name was a heading in a row a button tall, clipped to it: in a tall
    /// CJK font its lower half was cut off, as if the URL row covered it.
    #[test]
    fn the_request_name_is_drawn_whole() {
        let mut h = with_request("name-whole");
        h.state_mut().wb.open.as_mut().unwrap().draft.url = "http://x.test".into();
        h.run();
        let url = text_input(&h, 0).rect();
        // "r" is also the tab and the tree row; the name is the one just above the URL.
        let texts = painted_texts(&h);
        let (_, rect, clip) = (texts.iter())
            .filter(|(s, r, _)| s == "r" && r.top() < url.top())
            .max_by(|a, b| a.1.top().total_cmp(&b.1.top()))
            .unwrap();
        assert!(clip.contains_rect(*rect), "{rect:?} clipped by {clip:?}");
        assert!(rect.bottom() <= url.top(), "{rect:?} runs into {url:?}");
    }

    /// Ctrl+Z in the URL brought back the request open before: egui keeps undo history by
    /// widget id, and every request's URL field has the same one. Wiping it on a switch
    /// fixed that but lost each request's own history on a trip to another tab and back.
    #[test]
    fn undo_in_a_field_never_brings_back_another_requests_text() {
        let ws = workspace("undo-switch");
        for (name, url) in [("a", "http://a.test"), ("b", "http://b.test")] {
            let path = ws.create_request(&ws.collections(), name).unwrap();
            let req = Request {
                url: url.into(),
                ..Default::default()
            };
            ws.save_request(&path, &req).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        h.get_by_label("a").click();
        h.run();
        type_into(&mut h, 0, "/x");
        h.get_all_by_label("b").next().unwrap().click();
        h.run();
        text_input(&h, 0).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
        h.run();
        assert_eq!(draft(&h).url, "http://b.test");
        // …and back on the first, its own history is still there.
        h.get_all_by_label("a").next().unwrap().click();
        h.run();
        text_input(&h, 0).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
        h.run();
        assert_eq!(draft(&h).url, "http://a.test");
    }

    /// Renaming starts with the whole name selected, wherever the last rename left the
    /// cursor: typing replaces it.
    #[test]
    fn rename_starts_with_the_whole_name_selected() {
        let ws = workspace("rename-select");
        for name in ["abc", "hello"] {
            ws.create_request(&ws.collections(), name).unwrap();
        }
        let mut h = harness(ws);
        h.run();
        for (name, typed) in [("abc", "z"), ("hello", "y")] {
            h.get_by_label(name).click_secondary();
            h.run();
            button(&h, "Rename").click();
            h.run();
            h.event(egui::Event::Text(typed.into()));
            h.run();
            let Some(Dialog::Name { name, .. }) = &h.state().wb.dialog else {
                panic!("no rename dialog");
            };
            assert_eq!(name, typed);
            h.key_press(Key::Escape);
            h.run();
        }
    }

    /// Clicking a body type or an auth type changes nothing saved, so it isn't an edit;
    /// typing into it is. The tab's dot follows what is set, not what is picked.
    #[test]
    fn picking_a_body_or_auth_type_alone_is_not_an_edit() {
        let mut h = with_request("pick-type");
        let dirty = |h: &Harness<'_, App>| h.state().wb.open.as_ref().unwrap().dirty();
        h.get_by_label("Body").click();
        h.run();
        for kind in ["JSON", "Text", "Form", "Multipart", "Binary", "None"] {
            h.get_by_label(kind).click();
            h.run();
            assert!(!dirty(&h), "{kind}");
        }
        h.get_by_label("JSON").click();
        h.run();
        let blue = |h: &Harness<'_, App>| painted_dots(h, BLUE).len();
        let orange = |h: &Harness<'_, App>| painted_dots(h, ORANGE).len();
        assert_eq!((blue(&h), orange(&h)), (0, 0));
        h.get_by_label("Auth").click();
        h.run();
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("Inherit from parent");
        h.get(picker).click();
        h.run();
        h.get_by_label("Bearer token").click();
        h.run();
        assert!(!dirty(&h) && matches!(draft(&h).auth, Auth::Bearer { .. }));
        assert_eq!((blue(&h), orange(&h)), (0, 0));

        // Typed: an edit, a blue dot on Auth and an orange one on the tab and the name.
        type_into(&mut h, 1, "tok");
        assert!(dirty(&h));
        assert_eq!((blue(&h), orange(&h)), (1, 2));
        h.key_press_modifiers(Modifiers::COMMAND, Key::S);
        h.run();
        assert_eq!((blue(&h), orange(&h)), (1, 0));
    }

    /// NTLM picked and filled in on the Auth tab signs in to a server that checks the
    /// whole handshake: the fields reach the request, and Send takes the NTLM path.
    #[test]
    fn ntlm_picked_on_the_auth_tab_signs_in() {
        let (url, _) = apitool_core::ntlm::tests::iis("Password");
        let mut h = with_request("ntlm");
        type_into(&mut h, 0, &url);
        h.get_by_label("Auth").click();
        h.run();
        let picker = egui_kittest::kittest::By::new()
            .role(Role::ComboBox)
            .value("Inherit from parent");
        h.get(picker).click();
        h.run();
        // Last in the list, below the popup's fold: scrolled to, as a user would.
        h.get_by_label("NTLM").scroll_to_me();
        h.run();
        h.get_by_label("NTLM").click();
        h.run();
        type_into(&mut h, 1, "CORP\\User");
        h.get_by_role(Role::PasswordInput).click();
        h.run();
        h.get_by_role(Role::PasswordInput).type_text("Password");
        h.run();
        h.get_by_label("Send").click();
        wait(&mut h, |app| app.wb.response.is_some());
        let response = h.state().wb.response.as_ref().unwrap();
        let shown = response.result.as_ref().unwrap();
        let got = (shown.head.status, shown.text.as_str());
        assert_eq!(got, (200, "CORP\\User"));
    }

    /// The runner is a chip in the tab strip, lit while it covers the workbench. Opening a
    /// request hides it with its results kept (they used to be dropped without a word),
    /// the chip brings it back, Ctrl+Tab goes from it to the first tab, and × closes it.
    #[test]
    fn the_runner_waits_behind_its_chip_while_a_request_is_open() {
        let mut h = with_request("runner-chip");
        let root = h.state().wb.ws.collections();
        h.state_mut().wb.open_runner(root);
        h.run();
        let chip = "Run: All collections";
        // The tab: topmost, above the tree row and the runner's heading of the same name.
        fn top<'h>(h: &'h Harness<'_, App>, label: &'h str) -> egui_kittest::Node<'h> {
            (h.get_all_by_label(label))
                .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
                .unwrap()
        }
        let tab = |h: &Harness<'_, App>, label: &str| {
            top(h, label).accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
        };
        let pane = |h: &Harness<'_, App>| h.get_all_by_label(chip).count() == 2;
        assert!(tab(&h, chip) && !tab(&h, "r") && pane(&h));

        let click_tab = |h: &mut Harness<'_, App>, label: &str| {
            top(h, label).click();
            h.run();
        };
        click_tab(&mut h, "r");
        assert!(!tab(&h, chip) && tab(&h, "r") && !pane(&h));
        assert!(h.state().wb.runner.is_some(), "kept behind the chip");
        click_tab(&mut h, chip);
        assert!(tab(&h, chip) && !tab(&h, "r") && pane(&h));
        h.key_press_modifiers(Modifiers::CTRL, Key::Tab);
        h.run();
        assert!(!tab(&h, chip) && tab(&h, "r"));

        h.get_by_label("Close the runner").click();
        h.run();
        assert!(h.state().wb.runner.is_none() && h.query_by_label(chip).is_none());
    }

    /// A status message fades and an error stays until dismissed: they never cleared, so
    /// an old "Saved" read as news. A message sits before the workspace path, which a long
    /// path pushed it past; an error in a cell of its own at the right end, past RAM and
    /// the path, as beside RAM it read as part of it.
    #[test]
    fn a_message_fades_and_an_error_stays_until_dismissed() {
        let mut h = with_request("status");
        let path = h.state().wb.ws.root.display().to_string();
        h.state_mut().wb.status = "Saved r".into();
        h.run();
        let at = h.get_by_label("Saved r").rect();
        assert!(at.right() <= h.get_by_label(&path).rect().left());
        let age = |h: &mut Harness<'_, App>| {
            let since = &mut h.state_mut().wb.status_since.1;
            *since = since.checked_sub(STATUS_FADE).unwrap();
            h.run();
        };
        age(&mut h);
        assert!(h.query_by_label("Saved r").is_none());

        h.state_mut().wb.fail("Saving r: disk full");
        h.run();
        age(&mut h);
        let error = h.get_by_label("Saving r: disk full").rect();
        assert!(error.left() >= h.get_by_label(&path).rect().right());
        let ram = h.get_by_label_contains("RAM ").rect();
        assert!(error.left() >= ram.right());
        assert_eq!(painted_color(&h, "Saving r: disk full"), Some(RED));
        h.get_by_label("Dismiss").click();
        h.run();
        assert!(h.state().wb.status.is_empty());
        assert!(h.query_by_label("Saving r: disk full").is_none());
    }

    /// The response's Copy takes what the tab shows and says so: it copied the body from
    /// every tab, without a word. Tabs of rows (Cookies, Tests, Console) have none.
    #[test]
    fn response_copy_takes_what_the_tab_shows_and_says_so() {
        let mut h = with_request("copy-tab");
        show_response(&mut h, "application/json", r#"{"a":1}"#.into());
        let copy = |h: &mut Harness<'_, App>| {
            button(h, "Copy").click();
            (0..4).find_map(|_| {
                h.step();
                (h.output().platform_output.commands.iter()).find_map(|c| match c {
                    egui::OutputCommand::CopyText(text) => Some(text.clone()),
                    _ => None,
                })
            })
        };
        h.state_mut().wb.resp_tab = RespTab::Headers;
        h.run();
        assert_eq!(
            copy(&mut h).as_deref(),
            Some("content-type: application/json\n")
        );
        assert_eq!(h.state().wb.status, "Copied the headers");
        h.state_mut().wb.resp_tab = RespTab::Body;
        h.run();
        assert!(copy(&mut h).is_some_and(|t| t.contains("\"a\"")));
        assert_eq!(h.state().wb.status, "Copied the body");
        h.state_mut().wb.response.as_mut().unwrap().logs = vec!["hi".into()];
        h.state_mut().wb.resp_tab = RespTab::Console;
        h.run();
        let by = egui_kittest::kittest::By::new()
            .role(Role::Button)
            .label("Copy");
        assert!(h.query(by).is_none());
    }

    /// Import is where a first-time user looks: on the sidebar's toolbar and in the empty
    /// tree, not only in the ⋯ menu.
    #[test]
    fn import_is_offered_on_the_toolbar_and_in_the_empty_tree() {
        let mut h = harness(workspace("import-offer"));
        h.run();
        let imports: Vec<_> = h.get_all_by_label("Import…").map(|n| n.rect()).collect();
        assert_eq!(imports.len(), 2, "toolbar and empty tree");
        for at in imports {
            h.state_mut().wb.dialog = None;
            h.run();
            let node = (h.get_all_by_label("Import…")).find(|n| n.rect() == at);
            node.unwrap().click();
            h.run();
            assert!(matches!(h.state().wb.dialog, Some(Dialog::Paste { .. })));
        }
    }

    /// With the sidebar hidden, the environment shows and switches at the end of the tab
    /// strip: it was out of sight and out of reach.
    #[test]
    fn the_environment_stays_in_reach_with_the_sidebar_hidden() {
        use egui_kittest::kittest::By;
        let mut h = with_request("env-hidden");
        h.get_by_label("Sidebar").click();
        h.run();
        let url_row = h.get(By::new().role(Role::ComboBox).value("GET")).rect();
        let env = h.get(By::new().role(Role::ComboBox).value("dev"));
        assert!(env.rect().bottom() <= url_row.top(), "in the tab strip");
        env.click();
        h.run();
        h.get_by_label("No environment").click();
        h.run();
        assert!(h.state().wb.active_env.is_none());
    }

    /// Body, script and docs editors reach the bottom of the pane: twelve rows stopped
    /// above empty space, which read as the end of the page.
    #[test]
    fn editors_reach_the_bottom_of_the_pane() {
        let mut h = with_request("fill");
        h.set_size(egui::vec2(1600.0, 900.0));
        h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Text { text: "x".into() };
        for (i, tab) in [ReqTab::Body, ReqTab::Scripts, ReqTab::Docs]
            .into_iter()
            .enumerate()
        {
            h.state_mut().wb.req_tab = tab;
            h.run();
            let bottom = h.get_by_role(Role::MultilineTextInput).rect().bottom();
            assert!(bottom > 820.0 && bottom <= 900.0, "tab {i}: {bottom}");
        }
    }

    /// Each editor says what goes in it: Vars name a variable and take a path, an assert's
    /// path gets the wide column (it's the long part), a Settings checkbox carries its
    /// row's name for a screen reader, and No auth says it overrides the folders.
    #[test]
    fn each_editor_says_what_goes_in_it() {
        use egui_kittest::kittest::By;
        let mut h = with_request("says");
        let field = |h: &Harness<'_, App>, hint: &str| {
            (h.get_all_by_role(Role::TextInput))
                .find(|n| n.accesskit_node().placeholder() == Some(hint))
                .map(|n| n.rect())
        };
        h.state_mut().wb.req_tab = ReqTab::Vars;
        h.run();
        let var = field(&h, "Variable").unwrap();
        assert!(field(&h, "res.body.token").is_some());
        h.state_mut().wb.req_tab = ReqTab::Asserts;
        h.run();
        let path = field(&h, "res.body.items.length").unwrap();
        assert!(field(&h, "gt 0").is_some());
        assert!(path.width() > var.width() * 1.5, "{path:?} {var:?}");
        h.state_mut().wb.req_tab = ReqTab::Settings;
        h.run();
        let named = By::new().role(Role::CheckBox).label("Follow redirects");
        assert!(h.query(named).is_some());
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::None;
        h.run();
        let none = "Sent without credentials, whatever is set above.";
        assert!(h.query_by_label(none).is_some());
    }

    /// The name above the URL renames on a double-click, as a tab or a file name does.
    #[test]
    fn double_clicking_the_request_name_renames_it() {
        use egui_kittest::kittest::By;
        let mut h = with_request("rename-name");
        let url_row = h.get(By::new().role(Role::ComboBox).value("GET")).rect();
        // The tree and the tab say "r" too: the name is the one just above the URL.
        let name = (h.get_all_by_label("r"))
            .filter(|n| n.rect().bottom() <= url_row.top())
            .max_by(|a, b| a.rect().bottom().total_cmp(&b.rect().bottom()))
            .unwrap()
            .rect();
        // In one frame: the harness gives each queued event a frame of its own, a quarter
        // second apart, which is too slow for a double click.
        let at = name.center();
        h.event(egui::Event::PointerMoved(at));
        h.step();
        let button = egui::PointerButton::Primary;
        let modifiers = Modifiers::NONE;
        for pressed in [true, false, true, false] {
            let click = egui::Event::PointerButton {
                pos: at,
                button,
                pressed,
                modifiers,
            };
            h.input_mut().events.push(click);
        }
        h.run();
        let path = h.state().wb.open.as_ref().unwrap().path.clone();
        assert!(matches!(
            &h.state().wb.dialog,
            Some(Dialog::Name { kind: NameKind::Rename(p), .. }) if *p == path
        ));
    }

    /// A secret is masked until the eye shows it. A {{reference}} isn't the secret, only
    /// where it lives: it shows, coloured and completed, and typing the `{{` that turns
    /// a masked field into one keeps the focus, so the rest of the name lands there too.
    #[test]
    fn a_secret_is_masked_until_shown_and_a_reference_never_is() {
        let mut h = with_request("secret");
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::Basic {
            username: "ada".into(),
            password: String::new(),
        };
        h.run();
        let password = |h: &Harness<'_, App>| match &draft(h).auth {
            Auth::Basic { password, .. } => password.clone(),
            _ => unreachable!(),
        };
        let shown = |h: &Harness<'_, App>, v: &str| {
            (h.get_all_by_role(Role::TextInput)).any(|n| n.value().as_deref() == Some(v))
        };
        h.get_by_role(Role::PasswordInput).click();
        h.run();
        h.get_by_role(Role::PasswordInput).type_text("hunter2");
        h.run();
        assert_eq!(password(&h), "hunter2");
        let masked = h.get_by_role(Role::PasswordInput).value();
        assert!(
            masked.as_deref().is_some_and(|v| v != "hunter2"),
            "{masked:?}"
        );
        assert!(!shown(&h, "hunter2"));

        h.get_by_label("Show the secret").click();
        h.run();
        assert!(h.query_by_role(Role::PasswordInput).is_none());
        assert!(shown(&h, "hunter2"));
        h.get_by_label("Show the secret").click();
        h.run();
        assert!(!shown(&h, "hunter2"));

        if let Auth::Basic { password, .. } =
            &mut h.state_mut().wb.open.as_mut().unwrap().draft.auth
        {
            password.clear();
        }
        h.run();
        h.get_by_role(Role::PasswordInput).click();
        h.run();
        h.get_by_role(Role::PasswordInput).type_text("{{");
        h.run();
        h.get_by_label("Auth").type_text("pw}}");
        h.run();
        assert_eq!(password(&h), "{{pw}}");
        assert!(shown(&h, "{{pw}}") && h.query_by_role(Role::PasswordInput).is_none());
        assert!(h.query_by_label("Show the secret").is_none());
    }

    /// Switching auth types doesn't slide the form: every type's fields start at one x,
    /// and a secret is as wide as the field above it. An algorithm an import left empty
    /// shows the one signing uses, and JWT asks for the HS256 secret it signs with.
    #[test]
    fn auth_forms_line_up_and_an_empty_algorithm_shows_its_default() {
        use egui_kittest::kittest::By;
        let mut h = with_request("auth-forms");
        h.state_mut().wb.req_tab = ReqTab::Auth;
        let basic = Auth::Basic {
            username: "ada".into(),
            password: String::new(),
        };
        let kinds = [
            ("Bearer token", Auth::Bearer { token: "t".into() }),
            ("Basic auth", basic.clone()),
            (
                "API key",
                Auth::ApiKey {
                    key: "k".into(),
                    value: "v".into(),
                    in_query: false,
                },
            ),
            ("AWS Signature", Auth::AwsV4(model::AwsV4::default())),
            ("OAuth 1.0", Auth::OAuth1(model::OAuth1::default())),
            ("JWT Bearer", Auth::Jwt(model::Jwt::default())),
            ("Hawk", Auth::Hawk(model::Hawk::default())),
            (
                "Akamai EdgeGrid",
                Auth::EdgeGrid(model::EdgeGrid::default()),
            ),
            ("NTLM", Auth::Ntlm(model::Ntlm::default())),
        ];
        let roles = [
            Role::TextInput,
            Role::PasswordInput,
            Role::MultilineTextInput,
            Role::ComboBox,
        ];
        let mut starts = Vec::new();
        for (label, auth) in kinds {
            h.state_mut().wb.open.as_mut().unwrap().draft.auth = auth;
            h.run();
            let picker = h.get(By::new().role(Role::ComboBox).value(label)).rect();
            let left = (roles.iter().flat_map(|r| h.query_all_by_role(*r)))
                .map(|n| n.rect())
                .filter(|r| r.top() > picker.bottom() && r.left() >= picker.left())
                .map(|r| r.left())
                .fold(f32::INFINITY, f32::min);
            starts.push((label, left));
        }
        assert!(starts.iter().all(|(_, x)| *x == starts[0].1), "{starts:?}");

        h.state_mut().wb.open.as_mut().unwrap().draft.auth = basic;
        h.run();
        let username = (h.get_all_by_role(Role::TextInput))
            .find(|n| n.value().as_deref() == Some("ada"))
            .unwrap()
            .rect();
        let password = h.get_by_role(Role::PasswordInput).rect();
        assert_eq!(
            (password.left(), password.width()),
            (username.left(), username.width())
        );

        // Empty, as some imports leave them: what signing falls back to is what shows.
        let combo = |h: &Harness<'_, App>, v: &str| {
            h.query(By::new().role(Role::ComboBox).value(v)).is_some()
        };
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::Jwt(model::Jwt::default());
        h.run();
        assert!(combo(&h, "HS256") && h.query_by_role(Role::PasswordInput).is_some());
        assert!(h.query_by_label("Private key").is_none());
        // Into the query instead: the field under it names the parameter, not the prefix.
        assert!(h.query_by_label("Prefix").is_some());
        h.get_by_label("Query params").click_accesskit();
        h.run();
        assert!(matches!(&draft(&h).auth, Auth::Jwt(j) if j.in_query));
        assert!(h.query_by_label("Prefix").is_none() && h.query_by_label("Parameter").is_some());
        h.get_by_label("Secret is Base64").click_accesskit();
        h.run();
        assert!(matches!(&draft(&h).auth, Auth::Jwt(j) if j.base64_secret));
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::OAuth1(model::OAuth1::default());
        h.run();
        assert!(combo(&h, "HMAC-SHA1"));
        h.state_mut().wb.open.as_mut().unwrap().draft.auth = Auth::Hawk(model::Hawk::default());
        h.run();
        assert!(combo(&h, "sha256"));
    }

    /// Every protocol against public servers, through the same Send and Connect as a click:
    /// local fakes passed while real servers failed (h2 picked by ALPN broke WebSocket).
    /// They need the internet, so they're ignored; run them with
    /// `cargo test --lib ui_tests::public -- --ignored`.
    mod public {
        use super::*;

        /// Real servers are slower than local fakes.
        fn wait_for(h: &mut Harness<'_, App>, what: &str, done: impl Fn(&App) -> bool) {
            for _ in 0..1500 {
                h.step();
                if done(h.state()) {
                    h.step();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let events = (h.state().wb.stream.as_ref())
                .map(|s| s.events())
                .unwrap_or_default();
            panic!("timed out waiting for {what}; events: {events:?}");
        }

        fn events(app: &App) -> Vec<Event> {
            let s = app.wb.stream.as_ref();
            s.map(|s| s.events().into_iter().map(|(_, e)| e).collect())
                .unwrap_or_default()
        }

        fn ended(app: &App) -> bool {
            let ends = |e: &Event| matches!(e, Event::Error(_) | Event::Closed(_));
            events(app).iter().any(ends)
        }

        fn set(h: &mut Harness<'_, App>, method: &str, url: &str, body: Body) {
            let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
            (d.method, d.url, d.body) = (method.into(), url.into(), body);
            h.state_mut().wb.response = None;
            h.step();
        }

        /// Sends and returns status and body, or the error.
        fn send(h: &mut Harness<'_, App>) -> Result<(u16, String), String> {
            h.get_by_label("Send").click();
            let label = format!("{} {}", draft(h).method, draft(h).url);
            wait_for(h, &label, |app| {
                app.wb.pending.is_empty() && app.wb.response.is_some()
            });
            match &h.state().wb.response.as_ref().unwrap().result {
                Ok(view) => Ok((view.head.status, view.text.clone())),
                Err(e) => Err(e.clone()),
            }
        }

        /// Err with what happened when it didn't open.
        fn connect(h: &mut Harness<'_, App>, what: &str) -> Result<(), String> {
            h.get_by_label("Connect").click();
            let open = |app: &App| events(app).iter().any(|e| matches!(e, Event::Open(_)));
            wait_for(h, what, |app| open(app) || ended(app));
            match ended(h.state()) {
                true => Err(format!("{what}: {:?}", events(h.state()))),
                false => Ok(()),
            }
        }

        /// Sends `text` and waits for an incoming message holding it.
        fn echo(h: &mut Harness<'_, App>, what: &str, text: &str) -> Result<(), String> {
            h.state_mut().wb.compose.text = text.into();
            h.step();
            h.get_by_label("Send").click();
            wait_for(h, what, |app| heard(app, text) || ended(app));
            match heard(h.state(), text) {
                true => Ok(()),
                false => Err(format!("{what}: {:?}", events(h.state()))),
            }
        }

        /// One failing server shouldn't hide how the others did.
        fn all_ok(results: Vec<Result<(), String>>) {
            let failed: Vec<String> = results.into_iter().filter_map(Result::err).collect();
            assert!(failed.is_empty(), "{}", failed.join("\n"));
        }

        fn heard(app: &App, text: &str) -> bool {
            (events(app).iter()).any(|e| matches!(e, Event::In(t) if t.contains(text)))
        }

        fn disconnect(h: &mut Harness<'_, App>) {
            if h.state().wb.stream.as_ref().is_some_and(|s| s.live) {
                h.get_by_label("Disconnect").click();
                wait_for(h, "disconnect", |app| !app.wb.stream.as_ref().unwrap().live);
            }
        }

        fn json(text: &str) -> Body {
            Body::Json { text: text.into() }
        }

        #[test]
        #[ignore = "public servers"]
        fn http_methods() {
            let mut h = with_request("pub-http");
            let echo = "https://postman-echo.com";
            for m in ["GET", "DELETE"] {
                let url = format!("{echo}/{}?from=apitool", m.to_lowercase());
                set(&mut h, m, &url, Body::None);
                let (status, body) = send(&mut h).unwrap();
                assert_eq!(status, 200, "{m}: {body}");
                assert!(body.contains(r#""from": "apitool""#), "{m}: {body}");
            }
            for m in ["POST", "PUT", "PATCH"] {
                let url = format!("{echo}/{}", m.to_lowercase());
                set(&mut h, m, &url, json(r#"{"name": "ada", "n": 1}"#));
                let (status, body) = send(&mut h).unwrap();
                assert_eq!(status, 200, "{m}: {body}");
                assert!(
                    body.contains(r#""name": "ada""#),
                    "{m} echoes the body: {body}"
                );
            }
            for m in ["HEAD", "OPTIONS"] {
                set(&mut h, m, "https://httpbin.org/get", Body::None);
                let (status, body) = send(&mut h).unwrap();
                assert_eq!(status, 200, "{m}: {body}");
            }
            // Servers may refuse these, but an answer means they went out well formed.
            for m in ["TRACE", "QUERY", "CONNECT"] {
                // hyper refuses a CONNECT with a body before it goes out.
                let body = if m == "CONNECT" {
                    Body::None
                } else {
                    json("{}")
                };
                set(&mut h, m, "https://httpbin.org/anything", body);
                let (status, body) = send(&mut h).unwrap_or_else(|e| panic!("{m}: {e}"));
                assert!((200..500).contains(&status), "{m}: {status} {body}");
            }
        }

        #[test]
        #[ignore = "public servers"]
        fn graphql_schema_and_query() {
            let mut h = with_request("pub-graphql");
            let body = Body::GraphQL {
                query: r#"{ country(code: "TW") { name capital } }"#.into(),
                variables: String::new(),
            };
            set(
                &mut h,
                "GRAPHQL",
                "https://countries.trevorblades.com/",
                body,
            );
            h.state_mut().wb.req_tab = ReqTab::Body;
            h.run();
            h.get_by_label("Fetch schema").click();
            wait_for(&mut h, "the schema", |app| !app.wb.explorer.loading);
            let schema = h.state().wb.explorer.schema.as_ref().unwrap();
            assert!(schema.is_ok(), "{:?}", schema.as_ref().err());
            let (status, body) = send(&mut h).unwrap();
            assert_eq!(status, 200, "{body}");
            assert!(body.contains("Taiwan"), "{body}");
        }

        #[test]
        #[ignore = "public servers"]
        fn websockets() {
            let mut h = with_request("pub-ws");
            let mut results = Vec::new();
            for url in ["wss://ws.postman-echo.com/raw", "wss://echo.websocket.org"] {
                set(&mut h, "WS", url, Body::None);
                results.push(connect(&mut h, url).and_then(|()| echo(&mut h, url, "hi apitool")));
                disconnect(&mut h);
            }
            // The one from the report: behind Cloudflare, which picks h2 when offered.
            let url = "wss://sports-api.polymarket.com/ws";
            set(&mut h, "WS", url, Body::None);
            results.push(connect(&mut h, url));
            disconnect(&mut h);
            all_ok(results);
        }

        #[test]
        #[ignore = "public servers"]
        fn socketio() {
            let mut h = with_request("pub-socketio");
            // The echo is in the /socketio namespace; the default one stays silent.
            let url = "https://ws.postman-echo.com/socketio";
            set(&mut h, "SOCKETIO", url, Body::None);
            connect(&mut h, "socket.io").unwrap();
            echo(&mut h, "socket.io", r#"message "hi apitool""#).unwrap();
            disconnect(&mut h);
        }

        #[test]
        #[ignore = "public servers"]
        fn sse() {
            let mut h = with_request("pub-sse");
            let url = "https://postman-echo.com/server-events/3";
            set(&mut h, "SSE", url, Body::None);
            h.get_by_label("Connect").click();
            wait_for(&mut h, "the stream to end", ended);
            let got = events(h.state());
            let messages = got.iter().filter(|e| matches!(e, Event::In(_))).count();
            assert_eq!(messages, 3, "{got:?}");
        }

        #[test]
        #[ignore = "public servers"]
        fn grpc_reflection_unary_and_server_stream() {
            let mut h = with_request("pub-grpc");
            for url in ["http://grpcb.in:9000", "https://grpcb.in:9001"] {
                set(&mut h, "GRPC", url, json(r#"{"greeting": "apitool"}"#));
                let source = crate::grpc::source("", url, &[]);
                h.get_by_label("Reload").click();
                let listed = |app: &App| {
                    crate::grpc::methods(&source).is_ok_and(|m| !m.is_empty())
                        || app.wb.status.contains("rror")
                };
                wait_for(&mut h, url, listed);
                let methods = crate::grpc::methods(&source);
                assert!(
                    methods.is_ok(),
                    "{url}: {} {methods:?}",
                    h.state().wb.status
                );
                h.state_mut().wb.open.as_mut().unwrap().draft.rpc =
                    "hello.HelloService/SayHello".into();
                h.run();
                let (status, body) = send(&mut h).unwrap_or_else(|e| panic!("{url}: {e}"));
                assert_eq!(status, 200, "{url}: {body}");
                assert!(body.contains("hello apitool"), "{url}: {body}");

                let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
                d.rpc = "grpcbin.GRPCBin/DummyServerStream".into();
                d.body = json(r#"{"f_string": "x"}"#);
                h.run();
                h.get_by_label("Connect").click();
                wait_for(&mut h, url, ended);
                let got = events(h.state());
                let replies = got.iter().filter(|e| matches!(e, Event::In(_))).count();
                assert_eq!(replies, 10, "{url}: {got:?}");
            }
        }

        #[test]
        #[ignore = "public servers"]
        fn mqtt_on_every_transport() {
            let mut h = with_request("pub-mqtt");
            let brokers = [
                "mqtt://test.mosquitto.org:1883",
                // 8886: a public CA's certificate (8883's is mosquitto's own).
                "mqtts://test.mosquitto.org:8886",
                "ws://test.mosquitto.org:8080",
                "wss://test.mosquitto.org:8081",
                "mqtt://broker.emqx.io:1883",
                "mqtts://broker.emqx.io:8883",
                "ws://broker.emqx.io:8083/mqtt",
                "wss://broker.emqx.io:8084/mqtt",
            ];
            let mut results = Vec::new();
            for (i, url) in brokers.into_iter().enumerate() {
                let topic = format!("apitool/test/{}/{i}", std::process::id());
                set(&mut h, "MQTT", url, Body::None);
                let m = &mut h.state_mut().wb.open.as_mut().unwrap().draft.mqtt;
                m.topic = topic.clone();
                m.topics = vec![model::Topic {
                    filter: topic.clone(),
                    ..Default::default()
                }];
                h.step();
                let subscribed = |app: &App| {
                    let sub =
                        |e: &Event| matches!(e, Event::Info(t) if t.starts_with("subscribed"));
                    events(app).iter().any(sub) || ended(app)
                };
                let result = connect(&mut h, url).and_then(|()| {
                    wait_for(&mut h, url, subscribed);
                    echo(&mut h, url, "hi apitool")
                });
                results.push(result);
                disconnect(&mut h);
            }
            all_ok(results);
        }
    }

    /// The open request as a stream of `method`, connected, with messages in its log and
    /// the fourth opened under the list. No server: the log is filled in by hand.
    fn stream_with_a_message_open(h: &mut Harness<'_, App>, method: &str) {
        let app = h.state_mut();
        let open = app.wb.open.as_mut().unwrap();
        (open.draft.method, open.draft.url) = (method.into(), "nats://127.0.0.1:4222".into());
        let mut log = Log::default();
        log.push(Duration::ZERO, Event::Open("connected".into()));
        let message = |i: u64| format!(r#"[orders.new] {{"id": {i}, "sku": "A-{i}", "qty": 2}}"#);
        for i in 0..30 {
            log.push(Duration::from_millis(40 * i), Event::In(message(i)));
        }
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        app.wb.stream = Some(StreamSession {
            path: open.path.clone(),
            started: Instant::now(),
            opened: std::time::SystemTime::now(),
            log: Arc::new(std::sync::Mutex::new(log)),
            selected: Some((4, pretty_event(&message(3)))),
            outgoing: Some(Outgoing::Nats(tx)),
            grpc: None,
            socketio: false,
            live: true,
            filter: LogFilter::default(),
            abort: app.wb.rt.spawn(async {}).abort_handle(),
        });
        h.run_steps(3);
    }

    /// Not a check: every tab of every kind of request, each auth and body type, every
    /// dialog and settings page, as pictures for a UX review against Postman and Hoppscotch.
    /// `APITOOL_SHOTS=1 cargo test ux_tour -- --ignored`, into /tmp/apitool-shots/t-*.png;
    /// `APITOOL_SHOTS_LIGHT=1` takes them in the light theme.
    #[test]
    #[ignore = "screenshots for a UX review"]
    fn ux_tour() {
        let mut h = with_request("tour");
        if std::env::var_os("APITOOL_SHOTS_LIGHT").is_some() {
            h.state_mut().wb.appearance.theme = crate::appearance::Theme::Light;
            h.run();
        }
        tour(&mut h, &mut |h, name| shot(h, &format!("t-{name}")));
    }

    /// Every tab of every kind of request, each auth and body type, every dialog and
    /// settings page, a stream's log and the capture's with one of theirs opened: `see`
    /// is shown each, with a name for it.
    fn tour(h: &mut Harness<'static, App>, see: &mut dyn FnMut(&mut Harness<'static, App>, &str)) {
        use egui_kittest::kittest::By;
        let kinds = [
            ("GET", "https://{{host}}/users/{id}?page=1"),
            ("POST", "https://{{host}}/users"),
            ("GRAPHQL", "https://{{host}}/graphql"),
            ("WS", "wss://{{host}}/socket"),
            ("SSE", "https://{{host}}/events"),
            ("SOCKETIO", "http://{{host}}"),
            ("MQTT", "mqtt://{{host}}"),
            ("NATS", "nats://{{host}}"),
            ("GRPC", "{{host}}"),
        ];
        let tabs = [
            (ReqTab::Params, "params"),
            (ReqTab::Headers, "headers"),
            (ReqTab::Body, "body"),
            (ReqTab::Topics, "topics"),
            (ReqTab::Subjects, "subjects"),
            (ReqTab::Kv, "kv"),
            (ReqTab::Properties, "properties"),
            (ReqTab::Auth, "auth"),
            (ReqTab::Scripts, "scripts"),
            (ReqTab::Vars, "vars"),
            (ReqTab::Asserts, "asserts"),
            (ReqTab::Settings, "settings"),
            (ReqTab::Docs, "docs"),
        ];
        for (kind, url) in kinds {
            let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
            (d.method, d.url) = (kind.into(), url.into());
            // As typing the URL does.
            d.params_from_url();
            d.path_vars_from_url();
            if kind == "POST" {
                d.body = Body::Json {
                    text: r#"{"name": "Ada", "admin": false}"#.into(),
                };
            }
            h.run();
            for (tab, name) in tabs {
                h.state_mut().wb.req_tab = tab;
                h.run();
                // A tab the kind doesn't have falls back to its first: the same picture.
                if h.state().wb.req_tab == tab {
                    see(h, &format!("{}-{name}", kind.to_lowercase()));
                }
            }
        }

        let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
        (d.method, d.url) = ("POST".into(), "https://{{host}}/upload".into());
        h.state_mut().wb.req_tab = ReqTab::Body;
        let bodies = [
            ("none", Body::None),
            (
                "text",
                Body::Text {
                    text: "plain words".into(),
                },
            ),
            (
                "form",
                Body::Form {
                    fields: vec![KeyValue::new("q", "rust")],
                },
            ),
            (
                "multipart",
                Body::Multipart {
                    parts: vec![KeyValue::new("file", "@/tmp/a.png")],
                },
            ),
            (
                "file",
                Body::File {
                    path: "/tmp/a.png".into(),
                },
            ),
            (
                "base64",
                Body::Base64 {
                    text: "3q2+7w==".into(),
                },
            ),
            (
                "hex",
                Body::Hex {
                    text: "de ad be ef".into(),
                },
            ),
        ];
        for (name, body) in bodies {
            h.state_mut().wb.open.as_mut().unwrap().draft.body = body;
            h.run();
            see(h, &format!("body-{name}"));
        }

        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GET".into();
        h.state_mut().wb.req_tab = ReqTab::Auth;
        h.run();
        h.get(By::new().role(Role::ComboBox).value("Inherit from parent"))
            .click();
        h.run();
        see(h, "auth-list");
        h.key_press(Key::Escape);
        let auths = [
            (
                "bearer",
                Auth::Bearer {
                    token: "{{token}}".into(),
                },
            ),
            (
                "basic",
                Auth::Basic {
                    username: "ada".into(),
                    password: String::new(),
                },
            ),
            (
                "digest",
                Auth::Digest {
                    username: "ada".into(),
                    password: String::new(),
                },
            ),
            ("oauth2", Auth::OAuth2(model::OAuth2::default())),
            (
                "apikey",
                Auth::ApiKey {
                    key: "X-Key".into(),
                    value: String::new(),
                    in_query: false,
                },
            ),
            ("aws", Auth::AwsV4(model::AwsV4::default())),
            ("oauth1", Auth::OAuth1(model::OAuth1::default())),
            ("jwt", Auth::Jwt(model::Jwt::default())),
            ("hawk", Auth::Hawk(model::Hawk::default())),
            ("edgegrid", Auth::EdgeGrid(model::EdgeGrid::default())),
            ("ntlm", Auth::Ntlm(model::Ntlm::default())),
            ("none", Auth::None),
        ];
        for (name, auth) in auths {
            h.state_mut().wb.open.as_mut().unwrap().draft.auth = auth;
            h.run();
            see(h, &format!("auth-{name}"));
        }

        h.state_mut().wb.req_tab = ReqTab::Params;
        let json = r#"{"id":42,"name":"Ada","tags":["a","b"]}"#;
        show_response(h, "application/json", json.into());
        for (tab, name) in [
            (RespTab::Body, "body"),
            (RespTab::Headers, "headers"),
            (RespTab::Cookies, "cookies"),
            (RespTab::Timeline, "timeline"),
            (RespTab::Tests, "tests"),
            (RespTab::Console, "console"),
        ] {
            h.state_mut().wb.resp_tab = tab;
            h.run();
            see(h, &format!("resp-{name}"));
        }
        h.state_mut().wb.resp_tab = RespTab::Body;

        let close = |h: &mut Harness<'_, App>| {
            let app = h.state_mut();
            (app.wb.dialog, app.wb.env_editor, app.wb.runner) = (None, None, None);
            app.wb.folders.clear();
            (
                app.wb.settings,
                app.wb.cookie_manager,
                app.wb.code,
                app.wb.show_history,
            ) = (false, false, false, false);
            app.wb.load = None;
            h.run();
        };
        for (name, action) in [
            ("new-request", Action::NewRequest),
            ("new-folder", Action::NewFolder),
            ("new-env", Action::NewEnv),
            ("globals", Action::Globals),
            ("run", Action::RunCollection),
            ("import", Action::ImportAny),
            ("cookies", Action::Cookies),
            ("shortcuts", Action::Shortcuts),
            ("side-by-side", Action::SideBySide),
            ("no-response", Action::Response),
        ] {
            h.state_mut().act(action);
            h.run();
            see(h, &format!("do-{name}"));
            if matches!(action, Action::SideBySide | Action::Response) {
                h.state_mut().act(action);
            }
            close(h);
        }
        for (tab, name) in [
            (SettingsTab::General, "general"),
            (SettingsTab::Network, "network"),
            (SettingsTab::Updates, "updates"),
            (SettingsTab::Mcp, "mcp"),
            (SettingsTab::Sync, "sync"),
        ] {
            (h.state_mut().wb.settings, h.state_mut().wb.settings_tab) = (true, tab);
            h.run();
            see(h, &format!("settings-{name}"));
        }
        close(h);

        let top = h.state().wb.ws.collections();
        let dir = h.state().wb.ws.create_folder(&top, "api").unwrap();
        h.state_mut().wb.open_folder_editor(dir);
        for (tab, name) in [
            (FolderTab::Vars, "vars"),
            (FolderTab::Auth, "auth"),
            (FolderTab::Scripts, "scripts"),
            (FolderTab::Docs, "docs"),
        ] {
            let app = h.state_mut();
            app.wb.folders[app.wb.folder_at].tab = tab;
            h.run();
            see(h, &format!("folder-{name}"));
        }
        close(h);

        h.state_mut().wb.code = true;
        h.run();
        see(h, "code");
        close(h);
        h.state_mut().wb.show_history = true;
        h.run();
        see(h, "history");
        close(h);
        h.state_mut().wb.load = Some(LoadView {
            vus: 10,
            secs: 30,
            stats: None,
            abort: None,
        });
        h.run();
        see(h, "load");
        close(h);
        h.state_mut().wb.quick_look = true;
        h.run();
        see(h, "quick-look");
        h.state_mut().wb.quick_look = false;
        stream_with_a_message_open(h, "NATS");
        see(h, "stream-message");
        h.state_mut().wb.stream = None;
        h.state_mut().wb.open.as_mut().unwrap().draft.method = "GET".into();
        capture_with_a_flow_picked(h);
        see(h, "capture-flow");
        (h.state_mut().wb.capture, h.state_mut().wb.capture_shown) = (None, false);
        h.key_press_modifiers(Modifiers::COMMAND, Key::K);
        h.run();
        see(h, "switcher");
    }

    /// The capture pane with what went through it listed, and the fourth opened under the
    /// list.
    fn capture_with_a_flow_picked(h: &mut Harness<'_, App>) {
        use std::io::{Read, Write};
        let server = crate::http::tests::serve(|_| ("200 OK".into(), r#"{"id":7}"#.into()));
        h.state_mut().wb.capture_shown = true;
        h.run();
        h.get_by_label("Start capturing").click();
        h.run();
        let proxy = h.state_mut().wb.capturing().expect("listening");
        for i in 0..12 {
            let mut app = std::net::TcpStream::connect(proxy).unwrap();
            let url = format!("http://{server}/items/{i}");
            write!(
                app,
                "GET {url} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            app.read_to_string(&mut String::new()).unwrap();
        }
        wait_live(h, |app| {
            let flows = &app.wb.capture.as_ref().unwrap().flows;
            flows.with(|l| l.iter().filter(|f| f.elapsed.is_some()).count() == 12)
        });
        let view = h.state_mut().wb.capture.as_mut().unwrap();
        view.picked = view.flows.with(|l| Some(l[3].id));
        h.run_steps(3);
    }
}
