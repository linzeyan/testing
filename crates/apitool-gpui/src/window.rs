use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use apitool_core::appearance::WINDOW_BUTTON;
use apitool_core::i18n::t;
use apitool_core::store::Workspace;
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::editor::url_edited;
use apitool_core::workbench::palette::{ORANGE, method_rgb};
use apitool_core::workbench::sidebar::DropAt;
use apitool_core::workbench::text::{method_name, short_method};
use apitool_core::workbench::{Repaint, Workbench};
use futures::StreamExt as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::TreeState;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, window_paddings,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::auth::AuthForm;
use crate::body::BodyFields;
use crate::chrome::{CHIPS_ROW, TABS_ROW};
use crate::docs_tab::{DocsForm, ExamplesForm};
use crate::folder::FolderFields;
use crate::graphql::GqlFields;
use crate::import::ImportFields;
use crate::kv::KvTable;
use crate::req_settings::SettingsForm;
use crate::response::{ResponsePane, corner_dot};
use crate::runner::RunnerFields;
use crate::scripts::ScriptsForm;
use crate::settings::SettingsFields;
use crate::stream::StreamUi;
use crate::{theme, tree_menu};

pub type Bench = Workbench<Arc<RenderImage>, ()>;

actions!(
    apitool,
    [
        SendRequest,
        SaveRequest,
        CloseTab,
        NewRequest,
        ReopenTab,
        DeleteRows,
        Rename,
        Duplicate,
        ToggleSidebar,
        Confirm,
        Dismiss,
        OpenSettings,
        ImportAny,
        FindInResponse,
        ToggleResponse,
        SideBySide,
        ToggleComment,
        ToggleBlockComment,
        DeleteLines,
        MoveLinesUp,
        MoveLinesDown,
        CopyLinesUp,
        CopyLinesDown,
        FormatCode
    ]
);

/// Narrower than this, the response goes under the request whatever `side_by_side` says.
const NARROW: f32 = 1000.0;
/// The least the request is given, and a panel beside it (the code, the variables): with
/// less room for both, the sidebar gives way.
const MAIN_LEAST: f32 = 460.0;
const SIDE_LEAST: f32 = 240.0;
/// What a dialog keeps clear of the window's edges.
pub(crate) const DIALOG_MARGIN: f32 = 24.0;

pub fn bind(cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    let key = |mac_key, other| if mac { mac_key } else { other };
    cx.bind_keys([
        KeyBinding::new(
            key("cmd-enter", "ctrl-enter"),
            SendRequest,
            Some("ApiWindow"),
        ),
        KeyBinding::new(key("cmd-s", "ctrl-s"), SaveRequest, Some("ApiWindow")),
        KeyBinding::new(key("cmd-w", "ctrl-w"), CloseTab, Some("ApiWindow")),
        KeyBinding::new(key("cmd-n", "ctrl-n"), NewRequest, Some("ApiWindow")),
        KeyBinding::new(
            key("cmd-shift-t", "ctrl-shift-t"),
            ReopenTab,
            Some("ApiWindow"),
        ),
        // Delete, or ⌘⌫ on a Mac, whose keyboards have none. A text field takes both first.
        KeyBinding::new("delete", DeleteRows, Some("ApiWindow")),
        KeyBinding::new(
            key("cmd-backspace", "ctrl-backspace"),
            DeleteRows,
            Some("ApiWindow"),
        ),
        KeyBinding::new("f2", Rename, Some("ApiWindow")),
        KeyBinding::new(key("cmd-d", "ctrl-d"), Duplicate, Some("ApiWindow")),
        KeyBinding::new(key("cmd-\\", "ctrl-\\"), ToggleSidebar, Some("ApiWindow")),
        KeyBinding::new(key("cmd-,", "ctrl-,"), OpenSettings, Some("ApiWindow")),
        KeyBinding::new(key("cmd-o", "ctrl-o"), ImportAny, Some("ApiWindow")),
        KeyBinding::new("enter", Confirm, Some("Question")),
        KeyBinding::new("escape", Dismiss, Some("Question")),
        KeyBinding::new(key("cmd-f", "ctrl-f"), FindInResponse, Some("ApiWindow")),
        // VS Code's key for its bottom panel.
        KeyBinding::new(key("cmd-j", "ctrl-j"), ToggleResponse, Some("ApiWindow")),
        KeyBinding::new(
            key("cmd-alt-v", "ctrl-alt-v"),
            SideBySide,
            Some("ApiWindow"),
        ),
    ]);
    crate::find::bind(cx);
    // Ahead of the text field's own: Shift+Alt+arrows add a cursor there.
    let code = Some("CodeEditor > Input");
    cx.bind_keys([
        KeyBinding::new(key("cmd-/", "ctrl-/"), ToggleComment, code),
        KeyBinding::new("shift-alt-a", ToggleBlockComment, code),
        KeyBinding::new(key("cmd-shift-k", "ctrl-shift-k"), DeleteLines, code),
        KeyBinding::new("alt-up", MoveLinesUp, code),
        KeyBinding::new("alt-down", MoveLinesDown, code),
        KeyBinding::new("shift-alt-up", CopyLinesUp, code),
        KeyBinding::new("shift-alt-down", CopyLinesDown, code),
        KeyBinding::new("shift-alt-f", FormatCode, code),
    ]);
    crate::chrome::bind(cx);
}

pub struct ApiWindow {
    pub wb: Bench,
    pub(crate) repaint: Repaint,
    pub tree: Entity<TreeState>,
    pub(crate) methods: HashMap<SharedString, String>,
    /// Folders the user opened in the tree, by id; kept across rebuilds.
    pub(crate) expanded: HashSet<SharedString>,
    /// `wb.tree_changes` the tree was last built from.
    pub(crate) shown_tree: u64,
    /// The tree row under the pointer, and the one whose `⋯` menu is open: they show it.
    pub(crate) hovered: Option<SharedString>,
    pub(crate) more_open: Option<SharedString>,
    /// Where the rows dragged over the tree would land.
    pub(crate) drop_hint: Option<DropAt>,
    /// How fast a drag held near the tree's edge scrolls it, and whether that's going on.
    pub(crate) edge: f32,
    pub(crate) edge_running: bool,
    pub(crate) tab_scroll: ScrollHandle,
    pub(crate) cookie_list: ListState,
    /// Whether the tab strip was wider than its room when last laid out.
    tabs_overflow: bool,
    pub filter: Entity<InputState>,
    pub url: Entity<InputState>,
    /// Each open request's URL field, so its undo history is its own.
    pub(crate) urls: HashMap<PathBuf, Entity<InputState>>,
    pub response: Entity<EditorState>,
    pub params: Entity<KvTable>,
    pub path_vars: Entity<KvTable>,
    pub headers: Entity<KvTable>,
    pub vars: Entity<KvTable>,
    pub asserts: Entity<KvTable>,
    pub auth: Entity<AuthForm>,
    pub scripts: Entity<ScriptsForm>,
    pub settings: Entity<SettingsForm>,
    pub docs: Entity<DocsForm>,
    pub examples: Entity<ExamplesForm>,
    pub body: BodyFields,
    pub gql: GqlFields,
    /// The request whose draft the fields show.
    shown: Option<PathBuf>,
    pub(crate) resp: ResponsePane,
    /// The main area is too narrow for the response beside the request.
    pub(crate) narrow: bool,
    pub focus: FocusHandle,
    pub(crate) question: FocusHandle,
    pub name: Entity<InputState>,
    pub(crate) folder: Entity<SelectState<Vec<SharedString>>>,
    /// The name dialog's folders, as its Select lists them.
    pub(crate) folders: Vec<(String, PathBuf)>,
    /// The name dialog's fields hold the dialog's values.
    pub(crate) naming: bool,
    pub streams: StreamUi,
    pub(crate) settings_ui: SettingsFields,
    pub(crate) import_ui: ImportFields,
    pub(crate) folder_ui: FolderFields,
    pub(crate) runner_ui: RunnerFields,
    pub(crate) capture_ui: crate::capture::CaptureFields,
    pub(crate) load_ui: crate::load::LoadFields,
    /// Settings or the cookie jar, while over the window.
    pub(crate) modal: FocusHandle,
    pub(crate) env_ui: crate::env::EnvFields,
    pub(crate) auto_headers: bool,
    pub(crate) chrome: crate::chrome::ChromeFields,
    _subscriptions: Vec<Subscription>,
}

impl ApiWindow {
    pub fn new(ws: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let wb = Bench::new(ws, apitool_core::update::Edition::Gpui);
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Option<Duration>>();
        let later = tx.clone();
        let repaint = Repaint::new(move |wait| {
            let _ = tx.unbounded_send(wait);
        });
        cx.spawn_in(window, async move |this, cx| {
            // A wait is waited on aside, so a repeat's next send doesn't hold up the
            // answers; one at a time, the soonest.
            let mut wake: Option<std::time::Instant> = None;
            while let Some(wait) = rx.next().await {
                let now = std::time::Instant::now();
                if let Some(wait) = wait.filter(|w| !w.is_zero()) {
                    if wake.is_some_and(|at| at > now && at <= now + wait) {
                        continue;
                    }
                    wake = Some(now + wait);
                    let (timer, later) = (cx.background_executor().timer(wait), later.clone());
                    let fire = async move {
                        timer.await;
                        let _ = later.unbounded_send(Some(Duration::ZERO));
                    };
                    cx.background_executor().spawn(fire).detach();
                    continue;
                }
                if wait.is_some() {
                    wake = None;
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    this.wb.receive(&this.repaint.clone());
                    this.wb.serve_mcp(&this.repaint.clone());
                    this.background();
                    // A token granted on Send outlives the window.
                    this.wb.save_tokens();
                    this.sync(window, cx);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let tree = cx.new(|cx| TreeState::new(cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t("Filter by name")));
        let url = Self::new_url(window, cx);
        let response = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let resp = Self::new_response_pane(&response, window, cx);
        let name = cx.new(|cx| InputState::new(window, cx));
        let folder = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let params = cx.new(|cx| KvTable::new("params", true, window, cx));
        let path_vars = cx.new(|cx| KvTable::new("path-vars", true, window, cx).fixed(window, cx));
        let headers = cx.new(|cx| KvTable::new("headers", true, window, cx).completes_headers());
        let vars = cx.new(|cx| {
            KvTable::new("response-vars", false, window, cx).hints(
                t("Variable"),
                "res.body.token",
                window,
                cx,
            )
        });
        let asserts = cx.new(|cx| {
            KvTable::new("asserts", false, window, cx).wide_key().hints(
                "res.body.items.length",
                "gt 0",
                window,
                cx,
            )
        });
        let auth = cx.new(|_| AuthForm::new("auth"));
        let scripts = cx.new(|cx| ScriptsForm::new("scripts", window, cx));
        let settings = cx.new(|_| SettingsForm::new("settings"));
        let docs = cx.new(|cx| DocsForm::new("docs", window, cx));
        let examples = cx.new(|_| ExamplesForm::new());
        let (body, body_subscriptions) = BodyFields::new(window, cx);
        let (gql, gql_subscriptions) = GqlFields::new(window, cx);
        let mut subscriptions = vec![
            cx.subscribe(&tree, Self::tree_event),
            cx.subscribe_in(&filter, window, Self::filter_event),
            cx.subscribe_in(&name, window, Self::name_event),
            cx.subscribe_in(&folder, window, Self::folder_event),
            cx.subscribe_in(&params, window, Self::params_event),
            cx.subscribe_in(&path_vars, window, Self::path_vars_event),
            cx.subscribe_in(&headers, window, Self::headers_event),
            cx.subscribe_in(&vars, window, Self::vars_event),
            cx.subscribe_in(&asserts, window, Self::asserts_event),
            // Edits made outside the window (git pull, an editor) show when it's back.
            cx.observe_window_activation(window, |this, window, cx| {
                this.wb.sync();
                if window.is_window_active() {
                    this.wb.refresh_from_disk();
                }
                this.sync(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&resp.find, window, Self::find_event),
            cx.subscribe_in(&resp.filter, window, Self::json_filter_event),
            cx.subscribe_in(&auth, window, Self::auth_event),
            cx.subscribe_in(&scripts, window, Self::scripts_event),
            cx.subscribe_in(&settings, window, Self::settings_event),
            cx.subscribe_in(&docs, window, Self::docs_event),
            cx.subscribe_in(&examples, window, Self::examples_event),
        ];
        let streams = StreamUi::new(window, cx);
        let settings_ui = SettingsFields::new(window, cx);
        let import_ui = ImportFields::new(window, cx);
        let folder_ui = FolderFields::new(window, cx);
        let runner_ui = RunnerFields::new(window, cx);
        let (env_ui, env_subscriptions) = crate::env::EnvFields::new(window, cx);
        subscriptions.extend(env_subscriptions);
        let capture_ui = crate::capture::CaptureFields::new(window, cx);
        let load_ui = crate::load::LoadFields::new(window, cx);
        subscriptions.extend(crate::capture::capture_hooks(cx));
        subscriptions.extend(body_subscriptions);
        subscriptions.extend(gql_subscriptions);
        let (chrome, chrome_subscriptions) = crate::chrome::ChromeFields::new(window, cx);
        subscriptions.extend(chrome_subscriptions);
        let closing = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            (closing.update(cx, |this, cx| this.closing(window, cx))).unwrap_or(true)
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            wb,
            repaint,
            tree,
            methods: HashMap::new(),
            expanded: HashSet::new(),
            shown_tree: u64::MAX,
            hovered: None,
            more_open: None,
            drop_hint: None,
            edge: 0.0,
            edge_running: false,
            tab_scroll: ScrollHandle::new(),
            cookie_list: ListState::new(0, ListAlignment::Top, px(200.)).measure_all(),
            tabs_overflow: false,
            filter,
            url,
            urls: HashMap::new(),
            response,
            params,
            path_vars,
            headers,
            vars,
            asserts,
            auth,
            scripts,
            settings,
            docs,
            examples,
            body,
            gql,
            shown: None,
            resp,
            narrow: false,
            focus,
            question: cx.focus_handle(),
            name,
            folder,
            folders: Vec::new(),
            naming: false,
            streams,
            settings_ui,
            import_ui,
            folder_ui,
            runner_ui,
            capture_ui,
            load_ui,
            modal: cx.focus_handle(),
            env_ui,
            auto_headers: false,
            chrome,
            _subscriptions: subscriptions,
        };
        theme::set(&this.wb.appearance, window, cx);
        apitool_core::i18n::set(this.wb.appearance.language);
        this.sync(window, cx);
        this
    }

    fn new_url(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.example.com/users")
                .context_menu(false)
        });
        let sub = cx.subscribe_in(&url, window, Self::url_event);
        cx.on_release(move |_, _| drop(sub)).detach();
        url
    }

    fn url_event(
        &mut self,
        url: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let Some(open) = &mut self.wb.open else {
                    return;
                };
                open.draft.url = url.read(cx).value().to_string();
                match url_edited(&mut open.draft) {
                    Some(Ok(said)) => {
                        let url = open.draft.url.clone();
                        self.url.update(cx, |u, cx| u.set_value(url, window, cx));
                        self.wb.status = said;
                    }
                    Some(Err(e)) => (self.wb.status, self.wb.failed) = (e.clone(), e),
                    None => {}
                }
                self.sync_request(window, cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.send(window, cx),
            _ => {}
        }
    }

    /// Puts what the workbench holds into the fields that keep their own copy.
    pub(crate) fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.pin_busy_tab();
        let open = self
            .wb
            .open
            .as_ref()
            .map(|o| (o.path.clone(), o.draft.url.clone()));
        if open.as_ref().map(|(p, _)| p) != self.shown.as_ref() {
            self.urls.retain(|p, _| self.wb.tab_index(p).is_some());
            if let Some((path, _)) = &open {
                let url = match self.urls.get(path) {
                    Some(url) => url.clone(),
                    None => Self::new_url(window, cx),
                };
                self.streams.hinted = None;
                self.urls.insert(path.clone(), url.clone());
                if self.url.focus_handle(cx).is_focused(window) {
                    url.update(cx, |u, cx| u.focus(window, cx));
                }
                self.url = url;
            }
            let url = open.as_ref().map_or(String::new(), |(_, u)| u.clone());
            if self.url.read(cx).value() != url {
                self.url.update(cx, |u, cx| u.set_value(url, window, cx));
            }
            self.shown = open.map(|(p, _)| p);
            if let Some(path) = self.shown.clone() {
                self.reveal(&path);
                if let Some(ix) = self.wb.tab_index(&path) {
                    self.tab_scroll.scroll_to_item(ix);
                }
            }
            self.shown_tree = u64::MAX;
        }
        if let Some(path) = self.wb.reveal.take() {
            self.reveal(&path);
            self.shown_tree = u64::MAX;
        }
        if self.shown_tree != self.wb.tree_changes {
            self.reload_tree(cx);
        }
        self.sync_response(window, cx);
        self.sync_request(window, cx);
        self.sync_stream(window, cx);
        self.sync_folder(window, cx);
        self.sync_runner(window, cx);
        self.sync_settings(window, cx);
        self.sync_import(window, cx);
        self.sync_body(window, cx);
        self.sync_graphql(window, cx);
        self.sync_capture(window, cx);
        self.sync_load(window, cx);
        self.sync_dialog(window, cx);
        self.sync_env(window, cx);
        self.sync_chrome(window, cx);
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.folder_in_front() {
            _ if self.wb.env_editor.is_some() => drop(self.wb.save_env_editor()),
            true => self.wb.save_folder_editor(),
            false => {
                self.wb.save();
            }
        }
        self.sync(window, cx);
        cx.notify();
    }

    pub fn close_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.close_tab(&path);
        self.sync(window, cx);
        cx.notify();
    }

    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.activate(path, false);
        self.sync(window, cx);
        cx.notify();
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.send(&self.repaint.clone(), None);
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn method_color(method: &str) -> Hsla {
        method_rgb(method).map_or(gpui_kit::hsla(0., 0., 0.55, 1.), theme::color)
    }

    pub(crate) fn method_label(method: &str, min_w: Pixels) -> AnyElement {
        let color = Self::method_color(method);
        let label = div()
            .id(SharedString::from(format!("method-{method}")))
            .min_w(min_w)
            .flex_none()
            .flex()
            .items_center()
            .whitespace_nowrap()
            .text_xs()
            .font_semibold()
            .text_color(color);
        let label = match method_icon(method) {
            Some(icon) => {
                let name = SharedString::from(method_name(method).to_owned());
                label
                    .aria_label(name.clone())
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                    })
                    .child(Icon::new(icon).size_4().text_color(color))
            }
            None => label.child(short_method(method).to_owned()),
        };
        label.test_support().into_any_element()
    }

    /// `end`: it is the window's title bar, with this much room for the buttons.
    fn tab_bar(&self, end: Option<Pixels>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = (self.wb.open.as_ref())
            .filter(|_| !self.folder_in_front() && !self.runner_in_front())
            .and_then(|o| self.wb.tab_index(&o.path));
        let tabs = (self.wb.tabs.iter().enumerate()).map(|(ix, tab)| {
            let name = self.wb.name_of(&tab.path);
            let dirty = self.wb.tab_dirty(ix);
            let path = tab.path.clone();
            let method = (self.wb.open.as_ref())
                .filter(|o| o.path == tab.path)
                .map(|o| o.draft.method.clone())
                .or_else(|| self.method_of(&tab.path))
                .unwrap_or_default();
            let (close, middle) = (path.clone(), path);
            let close = Button::new(("close-tab", ix))
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .tooltip(t("Close tab"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_tab(close.clone(), window, cx)
                }));
            Tab::new()
                .label(name)
                .prefix(div().pl_2().child(Self::method_label(&method, px(0.))))
                .suffix(
                    div()
                        .relative()
                        .when(dirty, |row| {
                            let dot = corner_dot(theme::color(ORANGE));
                            row.child(dot.right_auto().left(px(-3.)).id(("dirty", ix)))
                        })
                        .child(close),
                )
                // A preview: the next request clicked in the tree takes this tab.
                .when(tab.preview, |tab| tab.italic())
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        this.close_tab(middle.clone(), window, cx)
                    }),
                )
        });
        let this = cx.entity().downgrade();
        let view = cx.entity();
        let scroll = self.tab_scroll.clone();
        let shown = self.tabs_overflow;
        div()
            .flex()
            .items_center()
            .pl(self.traffic_lights())
            .child(
                Button::new("sidebar-toggle")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::PanelLeft))
                    .tooltip(t("Show or hide the sidebar"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                TabBar::new("tab-bar")
                    .flex_1()
                    .min_w_0()
                    .track_scroll(&self.tab_scroll)
                    // A list of every tab at the end, while they don't all fit.
                    .menu(self.tabs_overflow)
                    .selected_index(selected.unwrap_or(usize::MAX))
                    .children(tabs)
                    .on_click(cx.listener(|this, ix: &usize, window, cx| {
                        if let Some(tab) = this.wb.tabs.get(*ix) {
                            let path = tab.path.clone();
                            this.open(path, window, cx);
                        }
                    }))
                    .context_menu(move |ix, menu, _, cx| tree_menu::tab_menu(&this, ix, menu, cx))
                    // The empty space is only there with something after it.
                    .when(end.is_some(), |bar| {
                        let empty = self.drag_area("tabs-empty", cx).flex_1().h(TABS_ROW);
                        bar.last_empty_space(empty).suffix(div())
                    }),
            )
            .when(self.wb.hide_sidebar, |row| {
                row.child(self.env_picker(true, cx))
            })
            .when_some(end, |row, room| {
                row.h(TABS_ROW).child(self.bar_end(room, cx))
            })
            .child(
                canvas(
                    move |_, _, cx| {
                        // Known once the strip is laid out: drawn again with the list or
                        // without it.
                        let overflow = scroll.max_offset().x > px(0.5);
                        if overflow != shown {
                            cx.defer(move |cx| {
                                view.update(cx, |this, cx| {
                                    this.tabs_overflow = overflow;
                                    cx.notify();
                                })
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .size_0(),
            )
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.wb.hide_sidebar = !self.wb.hide_sidebar;
        self.wb.save_state();
        cx.notify();
    }

    fn ask_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .wb
            .tree_target(self.wb.tree_focus && !self.wb.hide_sidebar);
        if let Some(path) = target.filter(|_| self.wb.dialog.is_none()) {
            let name = self.wb.name_of(&path);
            self.wb.dialog = Some(Dialog::name(NameKind::Rename(path), name));
            self.sync(window, cx);
            cx.notify();
        }
    }

    /// The request and its response: beside it or under it (stacked when narrow), or
    /// folded to a strip or a bar.
    fn split(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let beside = self.wb.side_by_side && !self.narrow;
        if self.wb.hide_response {
            let request = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.request_pane(cx));
            let folded = self.folded_response(beside, cx);
            return match beside {
                true => div()
                    .id("split-folded")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(request)
                    .child(folded),
                false => div()
                    .id("split-folded")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(request)
                    .child(folded),
            }
            .into_any_element();
        }
        let request = resizable_panel().size_range(px(160.)..Pixels::MAX);
        let (body, least) = match self.streaming() {
            true => (self.stream_pane(cx), self.stream_least()),
            false => (self.response_pane(cx), 120.),
        };
        let response = resizable_panel().size_range(px(least)..Pixels::MAX).child(
            div()
                .id("response-pane")
                .test_support()
                .size_full()
                .child(body),
        );
        match beside {
            true => h_resizable("split-side")
                .child(
                    request.child(
                        div()
                            .id("request-pane")
                            .test_support()
                            .size_full()
                            .child(self.request_pane(cx)),
                    ),
                )
                .child(response)
                .into_any_element(),
            false => v_resizable("split")
                .child(
                    request.size(px(420.)).child(
                        div()
                            .id("request-pane")
                            .test_support()
                            .size_full()
                            .child(self.request_pane(cx)),
                    ),
                )
                .child(response)
                .into_any_element(),
        }
    }

    fn method_of(&self, path: &Path) -> Option<String> {
        self.methods
            .get(path.display().to_string().as_str())
            .cloned()
    }
}

impl Render for ApiWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tick_chrome(window, cx);
        self.refresh_rpcs();
        self.env_ui.url_focused = self.url.read(cx).focus_handle(cx).is_focused(window);
        if self.wb.mcp.is_some() != self.wb.mcp_window || self.wb.mcp_rebind {
            self.repaint.now();
        }
        let shadow = window_paddings(window);
        let width = f32::from(window.viewport_size().width - shadow.left - shadow.right);
        let crowded =
            (self.wb.quick_look || self.wb.code_beside()) && width - 260. - MAIN_LEAST < SIDE_LEAST;
        let shows_sidebar = !self.wb.hide_sidebar && !crowded;
        let sidebar = if shows_sidebar { 260. } else { 0. };
        self.narrow = width - sidebar < NARROW;
        let page = match (self.folder_in_front(), self.runner_in_front()) {
            _ if self.wb.capture_shown => self.capture_page(cx),
            (_, true) => self.runner_page(cx),
            (true, _) => self.folder_page(cx),
            _ => None,
        };
        let chips = self.page_chips(cx);
        let own_bar = (self.chrome.own_bar).then(|| self.own_bar_height(chips.is_some(), window));
        // The buttons are in the window's corner: the panel's, while there is one.
        let room = own_bar.map(|_| match self.wb.quick_look {
            true => px(0.),
            false => px(3. * WINDOW_BUTTON),
        });
        let tabs_room = room.filter(|_| chips.is_none());
        let split = match (&page, &self.wb.open) {
            (None, Some(_)) => Some(self.split(cx)),
            _ => None,
        };
        let main = match self.wb.open {
            // The tabs stay in reach behind a page, none of them lit.
            _ if page.is_some() => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .when(!self.wb.tabs.is_empty(), |main| {
                    main.child(self.tab_bar(tabs_room, cx))
                })
                .child(div().flex_1().min_h_0().children(page)),
            Some(_) => div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.tab_bar(tabs_room, cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .flex_col()
                                .children(split.map(|split| div().flex_1().min_h_0().child(split))),
                        )
                        .children(self.code_panel(cx)),
                ),
            None => div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.tab_bar(tabs_room, cx))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(t(
                            "Open a request from the list, or make one with New request.",
                        )),
                ),
        };
        let quick_look = self.quick_look(window, cx).map(|panel| match own_bar {
            None => panel.into_any_element(),
            Some(height) => div()
                .h_full()
                .flex_none()
                .flex()
                .flex_col()
                .child(
                    self.drag_area("panel-top", cx)
                        .h(height)
                        .flex_none()
                        .border_l_1()
                        .border_color(cx.theme().border),
                )
                .child(panel.flex_1().min_h_0())
                .into_any_element(),
        });
        let settings = self.settings_modal(cx);
        let cookies = self.cookie_modal(cx);
        let environments = self.env_modal(cx);
        let dialog = self.dialog(cx);
        let covered =
            settings.is_some() || cookies.is_some() || environments.is_some() || dialog.is_some();
        let buttons = own_bar.map(|height| self.window_buttons(height, covered, window, cx));
        div()
            .key_context("ApiWindow")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SendRequest, w, cx| {
                if !this.wb.folder_shown {
                    this.send_shortcut(w, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SaveRequest, w, cx| this.save(w, cx)))
            .on_action(cx.listener(|this, _: &NewRequest, w, cx| {
                this.wb.new_request();
                this.sync(w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, w, cx| this.open_settings(None, w, cx)))
            .on_action(cx.listener(|this, _: &ImportAny, w, cx| this.open_import(w, cx)))
            .on_action(cx.listener(|this, _: &FindInResponse, w, cx| this.open_find(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleResponse, w, cx| this.toggle_response(w, cx)))
            .on_action(cx.listener(|this, _: &SideBySide, w, cx| this.toggle_side_by_side(w, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                if this.folder_in_front() {
                    this.wb.close_folder_page(this.wb.folder_at);
                    this.sync(w, cx);
                    cx.notify();
                } else if let Some(open) = &this.wb.open {
                    let path = open.path.clone();
                    this.close_tab(path, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReopenTab, w, cx| {
                if this.wb.dialog.is_none() {
                    this.wb.reopen_tab();
                    this.sync(w, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteRows, w, cx| {
                this.wb
                    .ask_delete(this.wb.tree_focus && !this.wb.hide_sidebar);
                this.sync(w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Rename, w, cx| this.ask_rename(w, cx)))
            .on_action(cx.listener(|this, _: &Duplicate, w, cx| {
                if let Some(path) = this.wb.open.as_ref().map(|o| o.path.clone())
                    && this.wb.dialog.is_none()
                {
                    this.wb.duplicate(&path);
                    this.sync(w, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .map(|root| self.chrome_actions(root, cx))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(shows_sidebar, |w| w.child(self.sidebar(cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .children(self.env_strip())
                            .children(chips.map(|chips| {
                                let row = div().pl(self.traffic_lights());
                                let Some(room) = room else {
                                    return row.child(chips);
                                };
                                let empty = self.drag_area("chips-empty", cx).flex_1().h_full();
                                let chips = chips.flex_1().min_w_0().overflow_hidden().py_0();
                                (row.flex().h(CHIPS_ROW))
                                    .child(chips.child(empty))
                                    .child(self.bar_end(room, cx))
                            }))
                            .child(main),
                    )
                    .children(quick_look),
            )
            .child(self.status_bar(cx))
            .children(settings)
            .children(cookies)
            .children(environments)
            .children(dialog)
            .children(buttons)
    }
}

pub fn open(ws: Workspace, cx: &mut App) {
    bind(cx);
    crate::settings::restart_on_quit(cx);
    let system = ws.load_state().appearance.system_title_bar;
    let options = crate::chrome::window_options(ws.load_window(), system, cx);
    gpui_kit::open_window(options, cx, |window, cx| {
        theme::apply(window, cx);
        let view = cx.new(|cx| ApiWindow::new(ws, window, cx));
        crate::chrome::started(&view, cx);
        if cfg!(windows) && apitool_core::update::restarted() {
            window.activate_window();
        }
        view
    })
    .detach_and_log_err(cx);
}

fn method_icon(method: &str) -> Option<Lucide> {
    Some(match method {
        "WS" => Lucide::ArrowLeftRight,
        "SOCKETIO" => Lucide::Zap,
        "MQTT" => Lucide::Radio,
        "NATS" => Lucide::Send,
        "SSE" => Lucide::Rss,
        "GRAPHQL" => Lucide::Waypoints,
        "GRPC" => Lucide::SquareFunction,
        _ => return None,
    })
}
