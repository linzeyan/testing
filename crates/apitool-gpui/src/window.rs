use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apitool_core::i18n::{t, tf};
use apitool_core::store::{Node, Workspace};
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::editor::url_edited;
use apitool_core::workbench::palette::{ORANGE, method_rgb, status_rgb};
use apitool_core::workbench::text::{human_size, short_method};
use apitool_core::workbench::{Repaint, Workbench};
use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::{TreeItem, TreeState, tree};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

pub type Bench = Workbench<(), ()>;

actions!(
    apitool,
    [SendRequest, SaveRequest, CloseTab, Confirm, Dismiss]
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
        KeyBinding::new("enter", Confirm, Some("Question")),
        KeyBinding::new("escape", Dismiss, Some("Question")),
    ]);
}

pub struct ApiWindow {
    pub wb: Bench,
    repaint: Repaint,
    pub tree: Entity<TreeState>,
    methods: HashMap<SharedString, String>,
    pub url: Entity<InputState>,
    pub response: Entity<EditorState>,
    /// The request whose draft the fields show.
    shown: Option<PathBuf>,
    /// What the response pane shows: status, body length, time.
    shown_response: Option<(u16, usize, Duration)>,
    pub focus: FocusHandle,
    question: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// Folders holding the open request start expanded, so it's in sight.
fn tree_items(
    nodes: &[Node],
    open: Option<&Path>,
    methods: &mut HashMap<SharedString, String>,
) -> Vec<TreeItem> {
    (nodes.iter())
        .map(|node| match node {
            Node::Folder {
                name,
                path,
                children,
                ..
            } => TreeItem::new(path.display().to_string(), name.clone())
                .folder(true)
                .expanded(open.is_some_and(|o| o.starts_with(path)))
                .children(tree_items(children, open, methods)),
            Node::Request {
                name, path, method, ..
            } => {
                let id: SharedString = path.display().to_string().into();
                methods.insert(id.clone(), method.clone());
                TreeItem::new(id, name.clone())
            }
        })
        .collect()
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

        let mut methods = HashMap::new();
        let open = wb.open.as_ref().map(|o| o.path.as_path());
        let items = tree_items(&wb.tree, open, &mut methods);
        let tree = cx.new(|cx| TreeState::new(cx).items(items));
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/users"));
        let response = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let subscriptions = vec![cx.subscribe_in(&url, window, Self::url_event)];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            wb,
            repaint,
            tree,
            methods,
            url,
            response,
            shown: None,
            shown_response: None,
            focus,
            question: cx.focus_handle(),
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
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .wb
            .open
            .as_ref()
            .map(|o| (o.path.clone(), o.draft.url.clone()));
        if open.as_ref().map(|(p, _)| p) != self.shown.as_ref() {
            let url = open.as_ref().map_or(String::new(), |(_, u)| u.clone());
            self.url.update(cx, |u, cx| u.set_value(url, window, cx));
            self.shown = open.map(|(p, _)| p);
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
        let asking = matches!(self.wb.dialog, Some(Dialog::Unsaved(_)));
        if asking && !self.question.is_focused(window) {
            window.focus(&self.question, cx);
        } else if !asking && self.question.is_focused(window) {
            window.focus(&self.focus, cx);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.wb.save();
        self.reload_tree(cx);
        cx.notify();
    }

    fn reload_tree(&mut self, cx: &mut Context<Self>) {
        let open = self.wb.open.as_ref().map(|o| o.path.as_path());
        let items = tree_items(&self.wb.tree, open, &mut self.methods);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
    }

    pub fn close_tab(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.close_tab(&path);
        self.sync(window, cx);
        cx.notify();
    }

    fn answer(&mut self, save: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        match save {
            Some(save) => self.wb.answer_unsaved(save),
            None => self.wb.dialog = None,
        }
        self.reload_tree(cx);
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

    fn method_label(method: &str) -> Div {
        let color = method_rgb(method).map_or(gpui_kit::hsla(0., 0., 0.55, 1.), theme::color);
        div()
            .w(px(40.))
            .flex_none()
            .text_xs()
            .font_semibold()
            .text_color(color)
            .child(short_method(method).to_owned())
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let methods = self.methods.clone();
        let open = self.wb.open.as_ref().map(|o| o.path.display().to_string());
        div()
            .id("sidebar")
            .w(px(260.))
            .h_full()
            .flex_none()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(tree(&self.tree, move |ix, entry, _, _, _| {
                let item = entry.item();
                let id = item.id.clone();
                let mark = match (entry.is_folder(), entry.is_expanded()) {
                    (true, true) => "▾",
                    (true, false) => "▸",
                    _ => "",
                };
                let row = div().flex().items_center().gap_1().text_sm();
                let row = match methods.get(&id) {
                    Some(method) => row.child(Self::method_label(method)),
                    None => row.child(div().w(px(12.)).child(mark)),
                };
                let this = this.clone();
                let request = methods.contains_key(&id);
                ListItem::new(("row", ix))
                    .selected(open.as_deref() == Some(id.as_ref()))
                    .pl(px(8. + 14. * entry.depth() as f32))
                    .py(px(2.))
                    .child(row.child(item.label.clone()))
                    .on_click(move |_, window, cx| {
                        if request {
                            let path = PathBuf::from(id.as_ref());
                            let _ = this.update(cx, |this, cx| this.open(path, window, cx));
                        }
                    })
            }))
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
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(Self::method_label(&method).w_auto().text_sm())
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

impl ApiWindow {
    fn question(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !matches!(self.wb.dialog, Some(Dialog::Unsaved(_))) {
            return None;
        }
        let name = self.wb.open.as_ref().map(|o| o.name()).unwrap_or_default();
        let card = div()
            .w(px(360.))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .child(div().font_semibold().child(t("Unsaved changes")))
            .child(
                div()
                    .text_sm()
                    .child(tf("Save changes to \"{}\"?", &[&name])),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("unsaved-cancel")
                            .label(t("Cancel"))
                            .on_click(cx.listener(|this, _, w, cx| this.answer(None, w, cx))),
                    )
                    .child(
                        Button::new("unsaved-discard").label(t("Discard")).on_click(
                            cx.listener(|this, _, w, cx| this.answer(Some(false), w, cx)),
                        ),
                    )
                    .child(
                        Button::new("unsaved-save")
                            .primary()
                            .label(t("Save"))
                            .on_click(cx.listener(|this, _, w, cx| this.answer(Some(true), w, cx))),
                    ),
            );
        Some(
            div()
                .id("question")
                .key_context("Question")
                .track_focus(&self.question)
                .on_action(cx.listener(|this, _: &Confirm, w, cx| this.answer(Some(true), w, cx)))
                .on_action(cx.listener(|this, _: &Dismiss, w, cx| this.answer(None, w, cx)))
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::hsla(0., 0., 0., 0.3))
                .child(card),
        )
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
            .on_action(cx.listener(|this, _: &SaveRequest, _, cx| this.save(cx)))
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
            .children(self.question(cx))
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
