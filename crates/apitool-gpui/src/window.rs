use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use apitool_core::i18n::t;
use apitool_core::model::METHODS;
use apitool_core::store::Workspace;
use apitool_core::workbench::editor::{fit_body, url_edited};
use apitool_core::workbench::palette::{ORANGE, method_rgb, status_rgb};
use apitool_core::workbench::text::{human_size, method_name, short_method};
use apitool_core::workbench::{Repaint, Workbench};
use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::TreeState;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

pub type Bench = Workbench<(), ()>;

actions!(
    apitool,
    [
        SendRequest,
        SaveRequest,
        CloseTab,
        NewRequest,
        Confirm,
        Dismiss
    ]
);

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
        KeyBinding::new("enter", Confirm, Some("Question")),
        KeyBinding::new("escape", Dismiss, Some("Question")),
    ]);
}

pub struct ApiWindow {
    pub wb: Bench,
    repaint: Repaint,
    pub tree: Entity<TreeState>,
    pub(crate) methods: HashMap<SharedString, String>,
    /// Folders the user opened in the tree, by id; kept across rebuilds.
    pub(crate) expanded: HashSet<SharedString>,
    /// `wb.tree_changes` the tree was last built from.
    pub(crate) shown_tree: u64,
    pub filter: Entity<InputState>,
    pub url: Entity<InputState>,
    pub response: Entity<EditorState>,
    /// The request whose draft the fields show.
    shown: Option<PathBuf>,
    /// What the response pane shows: status, body length, time.
    shown_response: Option<(u16, usize, Duration)>,
    pub focus: FocusHandle,
    pub(crate) question: FocusHandle,
    pub name: Entity<InputState>,
    pub(crate) folder: Entity<SelectState<Vec<SharedString>>>,
    /// The name dialog's folders, as its Select lists them.
    pub(crate) folders: Vec<(String, PathBuf)>,
    /// The name dialog's fields hold the dialog's values.
    pub(crate) naming: bool,
    _subscriptions: Vec<Subscription>,
}

impl ApiWindow {
    pub fn new(ws: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let wb = Bench::new(ws);
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Option<Duration>>();
        let repaint = Repaint::new(move |wait| {
            let _ = tx.unbounded_send(wait);
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(wait) = rx.next().await {
                if let Some(wait) = wait {
                    cx.background_executor().timer(wait).await;
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    this.wb.receive(&this.repaint.clone());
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
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/users"));
        let response = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let name = cx.new(|cx| InputState::new(window, cx));
        let folder = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&url, window, Self::url_event),
            cx.subscribe(&tree, Self::tree_event),
            cx.subscribe_in(&filter, window, Self::filter_event),
            cx.subscribe_in(&name, window, Self::name_event),
            cx.subscribe_in(&folder, window, Self::folder_event),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            wb,
            repaint,
            tree,
            methods: HashMap::new(),
            expanded: HashSet::new(),
            shown_tree: u64::MAX,
            filter,
            url,
            response,
            shown: None,
            shown_response: None,
            focus,
            question: cx.focus_handle(),
            name,
            folder,
            folders: Vec::new(),
            naming: false,
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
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
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.send(window, cx),
            _ => {}
        }
    }

    /// Puts what the workbench holds into the fields that keep their own copy.
    pub(crate) fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .wb
            .open
            .as_ref()
            .map(|o| (o.path.clone(), o.draft.url.clone()));
        if open.as_ref().map(|(p, _)| p) != self.shown.as_ref() {
            let url = open.as_ref().map_or(String::new(), |(_, u)| u.clone());
            self.url.update(cx, |u, cx| u.set_value(url, window, cx));
            self.shown = open.map(|(p, _)| p);
            if let Some(path) = self.shown.clone() {
                self.reveal(&path);
            }
            self.shown_tree = u64::MAX;
        }
        if self.shown_tree != self.wb.tree_changes {
            self.reload_tree(cx);
        }
        let view = self
            .wb
            .response
            .as_ref()
            .and_then(|s| s.result.as_ref().ok());
        let key = view.map(|v| (v.head.status, v.text.len(), v.head.elapsed));
        if key != self.shown_response {
            let text = view.map_or(String::new(), |v| v.text.clone());
            let lang = match view.is_some_and(|v| v.json) {
                true => "json",
                false => "text",
            };
            self.response.update(cx, |r, cx| {
                r.set_highlighter(lang, cx);
                r.set_value(text, window, cx);
            });
            self.shown_response = key;
        }
        self.sync_dialog(window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.save();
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

    pub fn pick_method(&mut self, method: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.wb.open {
            open.draft.method = method.to_owned();
            fit_body(&mut open.draft);
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn method_color(method: &str) -> Hsla {
        method_rgb(method).map_or(gpui_kit::hsla(0., 0., 0.55, 1.), theme::color)
    }

    pub(crate) fn method_label(method: &str) -> Div {
        let color = Self::method_color(method);
        div()
            .w(px(40.))
            .flex_none()
            .text_xs()
            .font_semibold()
            .text_color(color)
            .child(short_method(method).to_owned())
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = (self.wb.open.as_ref()).and_then(|o| self.wb.tab_index(&o.path));
        let tabs = (self.wb.tabs.iter().enumerate()).map(|(ix, tab)| {
            let name = self.wb.name_of(&tab.path);
            let dirty = self.wb.tab_dirty(ix);
            let path = tab.path.clone();
            let method = (self.wb.open.as_ref())
                .filter(|o| o.path == tab.path)
                .map(|o| o.draft.method.clone())
                .or_else(|| self.method_of(&tab.path))
                .unwrap_or_default();
            let close =
                Button::new(("close-tab", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t("Close tab"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_tab(path.clone(), window, cx)
                    }));
            Tab::new()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(Self::method_label(&method).w_auto())
                        .child(name)
                        .when(dirty, |row| {
                            row.child(
                                div()
                                    .id(("dirty", ix))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(theme::color(ORANGE)),
                            )
                        }),
                )
                .suffix(close)
        });
        TabBar::new("tabs")
            .selected_index(selected.unwrap_or(usize::MAX))
            .children(tabs)
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                if let Some(tab) = this.wb.tabs.get(*ix) {
                    let path = tab.path.clone();
                    this.open(path, window, cx);
                }
            }))
    }

    fn method_of(&self, path: &Path) -> Option<String> {
        self.methods
            .get(path.display().to_string().as_str())
            .cloned()
    }

    fn url_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let method = self
            .wb
            .open
            .as_ref()
            .map(|o| o.draft.method.clone())
            .unwrap_or_default();
        let pending = (self.wb.open.as_ref())
            .is_some_and(|o| self.wb.pending.iter().any(|p| p.path == o.path));
        let live = (self.wb.stream.as_ref())
            .is_some_and(|s| s.live && self.wb.open.as_ref().is_some_and(|o| o.path == s.path));
        let this = cx.entity().downgrade();
        let current = method.clone();
        let picker = Button::new("method")
            .ghost()
            .compact()
            .dropdown_caret(true)
            .disabled(pending || live)
            .tooltip(match pending || live {
                true => t("Disconnect first"),
                false => t("Method"),
            })
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(Self::method_color(&method))
                    .child(method_name(&method).to_owned()),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for m in METHODS {
                    // HTTP verbs above, the other kinds of request below.
                    if *m == "GRAPHQL" {
                        menu = menu.separator();
                    }
                    let this = this.clone();
                    let item = PopupMenuItem::element(move |_, _| {
                        div()
                            .text_sm()
                            .text_color(ApiWindow::method_color(m))
                            .child(method_name(m).to_owned())
                    })
                    .checked(current == *m)
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.pick_method(m, window, cx));
                    });
                    menu = menu.item(item);
                }
                menu
            });
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(picker)
            .child(div().flex_1().child(Input::new(&self.url)))
            .child(
                Button::new("send")
                    .primary()
                    .label(t("Send"))
                    .loading(pending)
                    .disabled(self.wb.open.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
    }

    fn response_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.wb.response.as_ref();
        let line = match shown.map(|s| &s.result) {
            Some(Ok(view)) => {
                let h = &view.head;
                div()
                    .flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .font_semibold()
                            .text_color(theme::color(status_rgb(h.status)))
                            .child(format!("{} {}", h.status, h.reason)),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} ms", h.elapsed.as_millis())),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(human_size(view.raw_size)),
                    )
            }
            Some(Err(e)) => div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(e.clone()),
            None => div(),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().px_3().py_2().child(line))
            .child(match shown {
                Some(_) => Editor::new(&self.response)
                    .readonly(true)
                    .flex_1()
                    .into_any_element(),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("Send the request to see its response here."))
                    .into_any_element(),
            })
    }
}

impl Render for ApiWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match self.wb.open {
            Some(_) => div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .child(self.tab_bar(cx))
                .child(self.url_bar(cx))
                .child(self.response_pane(cx)),
            None => div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .child(t(
                    "Open a request from the list, or make one with New request.",
                )),
        };
        div()
            .key_context("ApiWindow")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SendRequest, w, cx| this.send(w, cx)))
            .on_action(cx.listener(|this, _: &SaveRequest, w, cx| this.save(w, cx)))
            .on_action(cx.listener(|this, _: &NewRequest, w, cx| {
                this.wb.new_request();
                this.sync(w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                if let Some(open) = &this.wb.open {
                    let path = open.path.clone();
                    this.close_tab(path, w, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.sidebar(cx))
            .child(main)
            .children(self.dialog(cx))
    }
}

pub fn open(ws: Workspace, cx: &mut App) {
    bind(cx);
    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
        theme::apply(window, cx);
        cx.new(|cx| ApiWindow::new(ws, window, cx))
    })
    .detach_and_log_err(cx);
}
