use std::time::Duration;

use apitool_core::i18n::{t, tf};
use apitool_core::store::{self, ResponseMeta};
use apitool_core::workbench::editor::streams;
use apitool_core::workbench::palette::{GREEN, ORANGE, RED, status_rgb};
use apitool_core::workbench::response::{
    ResponseView, external_type, json_path_at, remember, time_details,
};
use apitool_core::workbench::tabs::RespTab;
use apitool_core::workbench::text::{ago, failure_line, human_size, status_meaning};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputState, RangeDecorationCollection};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::window::{ApiWindow, Bench};

/// What the response pane keeps of its own besides the body editor (`ApiWindow::response`).
pub(crate) struct ResponsePane {
    pub find: Entity<InputState>,
    pub filter: Entity<InputState>,
    pub(crate) marks: RangeDecorationCollection,
    /// The body the editor holds: where its text is, how long, and when it came.
    pub(crate) body: Option<(usize, usize, Duration)>,
    pub(crate) wrap: Option<bool>,
    /// The hits the marks were drawn for, and the current one.
    pub(crate) marked: Option<(usize, usize, usize)>,
    /// Tests tab: all (None), or only passed or failed ones.
    pub tests_only: Option<bool>,
    /// The filter field's placeholder, as last set.
    pub(crate) hint: &'static str,
    /// The save dialog's path is in the name field.
    pub(crate) saving: bool,
    /// The History menu is open.
    pub past_open: bool,
    /// A one-second tick runs while a send of the open request is pending.
    pub(crate) ticking: bool,
    /// The body's line under the pointer, which shows its `+`.
    pub(crate) pick_row: Option<usize>,
    /// Where the body with its `+`s was last laid out: only the lines in it get one.
    pub(crate) picks_area: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
}

pub(crate) type View = ResponseView<std::sync::Arc<RenderImage>>;

pub(crate) fn view(wb: &Bench) -> Option<&View> {
    wb.response.as_ref()?.result.as_ref().ok()
}

pub(crate) fn view_mut(wb: &mut Bench) -> Option<&mut View> {
    wb.response.as_mut()?.result.as_mut().ok()
}

fn tool(id: impl Into<ElementId>, icon: impl Into<Icon>, tip: impl Into<SharedString>) -> Button {
    Button::new(id).ghost().xsmall().icon(icon).tooltip(tip)
}

pub(crate) fn named(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> base::ObservedElement<Stateful<Div>> {
    let text = text.into();
    div()
        .id(id)
        .aria_label(text.clone())
        .child(text)
        .test_support()
}

/// A cell for a number that grows, as wide as the widest of `most` whatever the digits
/// (some fonts' differ in width), so what follows it stays where it is.
pub(crate) fn steady(most: &[&str]) -> Div {
    let digit = |c: char| c.is_ascii_digit();
    let widths = (most.iter())
        .flat_map(|text| (0..=9).map(move |d| text.replace(digit, &d.to_string())))
        .map(|text| div().h_0().overflow_hidden().invisible().child(text));
    div()
        .flex()
        .flex_none()
        .flex_col()
        .whitespace_nowrap()
        .children(widths)
}

/// A dot over the last letter of the label it's a child of (which is `relative`): beside
/// the text it widened a tab as it came, and moved the ones after it. The tab bar clips
/// each tab to its text's width and 2 px above it.
pub(crate) fn corner_dot(color: gpui_kit::Hsla) -> Div {
    div()
        .absolute()
        .top(px(-2.))
        .right_0()
        .size(px(5.))
        .rounded_full()
        .bg(color)
}

/// A hover note, its text named for what reads it out.
pub(crate) fn tip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |window, cx| {
        let text = text.clone();
        Tooltip::element(move |_, _| {
            let lines = text.lines().map(|l| div().child(l.to_owned()));
            div()
                .id("tooltip")
                .aria_label(text.clone())
                .children(lines)
                .test_support()
        })
        .build(window, cx)
    }
}

pub(crate) fn key_text(cx: &App, mac: &'static str, other: &'static str) -> String {
    let key = if cx.platform_info().is_mac() {
        mac
    } else {
        other
    };
    Keystroke::parse(key).map_or_else(|_| key.to_owned(), |k| Kbd::format(&k))
}

impl ApiWindow {
    pub(crate) fn new_response_pane(
        body: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ResponsePane {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder(t("Find")));
        let filter = cx.new(|cx| InputState::new(window, cx));
        let marks = body.update(cx, |b, cx| {
            b.set_context_menu_enabled(false);
            b.set_fold_placeholder_renderer(
                Some(std::rc::Rc::new(|_| {
                    div().px_1().child("…").into_any_element()
                })),
                cx,
            );
            b.create_range_decorations_collection(Vec::new(), cx)
        });
        ResponsePane {
            find,
            filter,
            marks,
            body: None,
            wrap: None,
            marked: None,
            tests_only: None,
            hint: "",
            saving: false,
            past_open: false,
            ticking: false,
            pick_row: None,
            picks_area: Default::default(),
        }
    }

    /// Puts the shown response into the body editor and the find and filter fields when
    /// it changed; decodes a picture to show.
    pub(crate) fn sync_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_pending(cx);
        if let Some(shown) = &mut self.wb.response {
            self.wb.resp_tab = shown.fit(self.wb.resp_tab);
        }
        let wrap = self.wb.wrap_response;
        if self.resp.wrap != Some(wrap) {
            self.response
                .update(cx, |r, cx| r.set_soft_wrap(wrap, window, cx));
            self.resp.wrap = Some(wrap);
        }
        let key = view(&self.wb).map(|v| (v.text.as_ptr() as usize, v.text.len(), v.head.elapsed));
        if key != self.resp.body {
            let (text, lang) = match view(&self.wb) {
                Some(v) if v.held.is_none() && v.head.bytes.is_none() => {
                    (v.text.clone(), if v.json { "json" } else { "text" })
                }
                _ => (String::new(), "text"),
            };
            self.response.update(cx, |r, cx| {
                r.set_highlighter(lang, cx);
                r.set_value(text, window, cx);
            });
            self.resp.body = key;
            self.resp.marked = None;
        }
        self.sync_preview(window);
        self.sync_find(window, cx);
    }

    /// While a send of the open request is pending, a repaint a second, for its count.
    fn tick_pending(&mut self, cx: &mut Context<Self>) {
        if self.resp.ticking || self.pending_since().is_none() {
            return;
        }
        self.resp.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let going = this.update(cx, |this, cx| {
                    let going = this.pending_since().is_some();
                    this.resp.ticking = going;
                    cx.notify();
                    going
                });
                if !going.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn pending_since(&self) -> Option<std::time::Instant> {
        let open = self.wb.open.as_ref()?;
        let p = self.wb.pending.iter().find(|p| p.path == open.path)?;
        Some(p.started)
    }

    pub(crate) fn toggle_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.hide_response = !self.wb.hide_response;
        self.wb.save_state();
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn toggle_side_by_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.wb.side_by_side, self.wb.hide_response) = (!self.wb.side_by_side, false);
        self.wb.save_state();
        self.sync(window, cx);
        cx.notify();
    }

    fn pick_resp_tab(&mut self, tab: RespTab, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.resp_tab = tab;
        self.sync(window, cx);
        cx.notify();
    }

    /// Raw, Pretty or (an SVG's) Preview; the choice of Raw is kept for the content type.
    pub(crate) fn show_as(
        &mut self,
        pretty: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = view_mut(&mut self.wb) else {
            return;
        };
        let before = v.pretty;
        match pretty {
            Some(pretty) => {
                v.preview = false;
                v.set_pretty(pretty);
            }
            None => {
                v.preview = true;
                v.find.close();
            }
        }
        if before != v.pretty {
            self.wb.remember_pretty();
            self.wb.save_state();
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn act(&mut self, f: impl FnOnce(&mut Bench), window: &mut Window, cx: &mut Context<Self>) {
        f(&mut self.wb);
        self.sync(window, cx);
        cx.notify();
    }

    fn fold_button(&self, cx: &mut Context<Self>) -> Button {
        let beside = self.wb.side_by_side && !self.narrow;
        let (id, icon, what) = match (self.wb.hide_response, beside) {
            (true, true) => ("resp-show", IconName::ChevronLeft, t("Show the response")),
            (true, false) => ("resp-show", IconName::ChevronUp, t("Show the response")),
            (false, true) => ("resp-hide", IconName::ChevronRight, t("Hide the response")),
            (false, false) => ("resp-hide", IconName::ChevronDown, t("Hide the response")),
        };
        let key = key_text(cx, "cmd-j", "ctrl-j");
        tool(id, icon, format!("{what} ({key})"))
            .on_click(cx.listener(|this, _, w, cx| this.toggle_response(w, cx)))
    }

    /// The response folded: a bar under the request, or a strip beside it, that still
    /// says how the last send went.
    pub(crate) fn folded_response(&self, beside: bool, cx: &mut Context<Self>) -> AnyElement {
        let streaming =
            (self.wb.open.as_ref()).is_some_and(|o| streams(&o.draft, &self.wb.grpc_methods));
        let pending = self.pending_since().is_some();
        let muted = cx.theme().muted_foreground;
        let what = match (pending, &self.wb.response) {
            (true, _) => named("resp-folded-status", t("Sending…")).text_color(muted),
            (false, Some(shown)) if !streaming && self.wb.load.is_none() => {
                match (&shown.result, beside) {
                    (Ok(v), true) => {
                        let s = v.head.status;
                        named("resp-folded-status", s.to_string())
                            .font_semibold()
                            .text_color(theme::color(status_rgb(s)))
                            .tooltip(tip(t(status_meaning(s))))
                    }
                    (Ok(v), false) => self
                        .status_line(v, cx)
                        .id("resp-folded-status")
                        .test_support(),
                    (Err(e), _) => named("resp-folded-status", t("Request failed"))
                        .text_color(theme::color(RED))
                        .tooltip(tip(e.clone())),
                }
            }
            _ => named("resp-folded-status", t("Response")).text_color(muted),
        };
        let bar = match beside {
            true => div()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .py_2(),
            false => div().w_full().flex().items_center().gap_2().px_3().py_1(),
        };
        bar.id("resp-folded")
            .flex_none()
            .text_sm()
            .border_color(cx.theme().border)
            .when(beside, |b| b.border_l_1())
            .when(!beside, |b| b.border_t_1())
            .child(self.fold_button(cx))
            .child(what)
            .into_any_element()
    }

    /// Status (hover: what it means), time (hover: where it went), size (hover: headers
    /// and body) and version.
    fn status_line(&self, v: &View, cx: &App) -> Div {
        let h = &v.head;
        let muted = cx.theme().muted_foreground;
        let (size, sizes, cut) = v.size_details();
        let mut time =
            named("resp-time", format!("{} ms", h.elapsed.as_millis())).text_color(muted);
        if let Some(details) = time_details(h) {
            time = time.tooltip(tip(details));
        }
        div()
            .flex()
            .items_center()
            .gap_3()
            .text_sm()
            .child(
                named("resp-status", format!("{} {}", h.status, h.reason))
                    .font_semibold()
                    .text_color(theme::color(status_rgb(h.status)))
                    .tooltip(tip(t(status_meaning(h.status)))),
            )
            .child(time)
            .child(
                named("resp-size", size)
                    .text_color(match cut {
                        true => theme::color(ORANGE),
                        false => muted,
                    })
                    .tooltip(tip(sizes)),
            )
            .child(div().text_color(muted).child(h.version.clone()))
    }

    fn past_menu(&self, past: &[ResponseMeta], cx: &mut Context<Self>) -> Option<AnyElement> {
        if past.is_empty() {
            return None;
        }
        let shown = self.wb.response.as_ref().and_then(|s| s.past);
        let label = match past.iter().find(|m| Some(m.id) == shown) {
            Some(m) => tf("History: {}", &[&ago(m.at)]),
            None => t("History").into(),
        };
        let button = Button::new("resp-past")
            .ghost()
            .xsmall()
            .label(label)
            .dropdown_caret(true)
            .selected(self.resp.past_open)
            .tooltip(tf(
                "Earlier responses to this request (the last {})",
                &[&store::MAX_RESPONSES],
            ))
            .on_click(cx.listener(|this, _, _, cx| {
                this.resp.past_open = !this.resp.past_open;
                cx.notify();
            }));
        let rows = past.iter().enumerate().map(|(i, m)| {
            let size = human_size(m.size) + if m.cut { "+" } else { "" };
            let text = format!("{}  ·  {} ms  ·  {size}  ·  {}", m.status, m.ms, ago(m.at));
            let id = m.id;
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new(("past-pick", i))
                        .ghost()
                        .small()
                        .w(px(270.))
                        .selected(shown == Some(id))
                        .child(
                            div()
                                .w_full()
                                .text_color(theme::color(status_rgb(m.status)))
                                .child(text.clone()),
                        )
                        .accessibility_label(text)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.resp.past_open = false;
                            this.act(|wb| wb.pick_response(id), w, cx)
                        })),
                )
                .child(
                    tool(
                        ("past-delete", i),
                        IconName::Close,
                        t("Delete this response"),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.act(|wb| wb.delete_response(id), w, cx)
                    })),
                )
        });
        let panel = div()
            .id("past-menu")
            .occlude()
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .children(rows)
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(
                Button::new("past-clear")
                    .ghost()
                    .small()
                    .icon(IconName::Delete)
                    .label(t("Clear response history"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.resp.past_open = false;
                        this.act(|wb| wb.clear_responses(), w, cx)
                    })),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.resp.past_open = false;
                cx.notify();
            }));
        Some(
            div()
                .child(button)
                .when(self.resp.past_open, |d| {
                    d.child(deferred(anchored().snap_to_window().child(panel)).with_priority(1))
                })
                .into_any_element(),
        )
    }

    /// The status, and what can be done with the response, at its right.
    fn response_bar(&self, past: &[ResponseMeta], cx: &mut Context<Self>) -> Div {
        let Some(shown) = &self.wb.response else {
            return div();
        };
        let tab = self.wb.resp_tab;
        let line = match &shown.result {
            Ok(v) => self.status_line(v, cx),
            // The reason in the bar too, as Postman's "Could not send request" does.
            Err(e) => div().min_w_0().child(
                named("resp-status", failure_line(e))
                    .text_sm()
                    .truncate()
                    .text_color(theme::color(RED))
                    .tooltip(tip(e.clone())),
            ),
        };
        let mut actions = div().flex().items_center().gap_1().flex_none();
        actions = actions.children(self.past_menu(past, cx));
        if let Ok(v) = &shown.result {
            let binary = v.head.bytes.is_some();
            if let Some(what) = v.copy_label(tab) {
                actions = actions.child(tool("resp-copy", IconName::Copy, what).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(v) = view(&this.wb) {
                            let (text, done) = v.copied(tab);
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            this.wb.status = done.into();
                        }
                        cx.notify();
                    }),
                ));
            }
            actions = actions.child(
                Button::new("resp-save")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::Download))
                    .accessibility_label(t("Save…"))
                    .tooltip(t("Save the body to a file, as received"))
                    .on_click(
                        cx.listener(|this, _, w, cx| this.act(|wb| wb.ask_save_body(), w, cx)),
                    ),
            );
            if external_type(&v.head).is_some() {
                actions = actions.child(
                    tool(
                        "resp-open",
                        IconName::ExternalLink,
                        t("Show it in your browser, or the system's PDF viewer"),
                    )
                    .on_click(
                        cx.listener(|this, _, w, cx| this.act(|wb| wb.open_external(), w, cx)),
                    ),
                );
            }
            // Examples hold text.
            if !binary {
                actions = actions.child(
                    tool(
                        "resp-example",
                        Icon::new(Lucide::Bookmark),
                        t("Save as example: keep this response with the request"),
                    )
                    .on_click(cx.listener(|this, _, w, cx| {
                        let example = view(&this.wb).map(|v| v.example());
                        this.act(
                            |wb| example.into_iter().for_each(|e| wb.save_example(e)),
                            w,
                            cx,
                        )
                    })),
                );
            }
        }
        actions = actions.child(self.fold_button(cx));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .pt_2()
            .child(line)
            .child(actions)
    }

    fn tabs_row(&self, cx: &mut Context<Self>) -> Div {
        let Some(shown) = &self.wb.response else {
            return div();
        };
        let tab = self.wb.resp_tab;
        let passed = shown.tests.iter().filter(|t| t.passed).count();
        let mut shown_tabs = Vec::new();
        let mut labels: Vec<AnyElement> = Vec::new();
        let mut add = |kind: RespTab, label: AnyElement| {
            shown_tabs.push(kind);
            labels.push(label);
        };
        let plain = |s: String| div().child(s).into_any_element();
        match &shown.result {
            Ok(v) => {
                add(RespTab::Body, plain(t("Body").into()));
                add(
                    RespTab::Headers,
                    plain(tf("Headers ({})", &[&v.head.headers.len()])),
                );
                if !v.cookies.is_empty() {
                    add(
                        RespTab::Cookies,
                        plain(tf("Cookies ({})", &[&v.cookies.len()])),
                    );
                }
                // gRPC goes out its own way and isn't recorded.
                if !v.head.sent.method.is_empty() {
                    add(RespTab::Timeline, plain(t("Timeline").into()));
                }
            }
            Err(_) => add(RespTab::Body, plain(t("Error").into())),
        }
        // Always there, as Postman's Test Results: hidden, it was never found.
        let tests = match (shown.tests.len(), passed == shown.tests.len()) {
            (0, _) => plain(t("Tests").into()),
            (n, all) => div()
                .text_color(theme::color(if all { GREEN } else { RED }))
                .child(tf("Tests ({}/{})", &[&passed, &n]))
                .into_any_element(),
        };
        add(RespTab::Tests, tests);
        if !shown.logs.is_empty() {
            add(
                RespTab::Console,
                plain(tf("Console ({})", &[&shown.logs.len()])),
            );
        }
        let selected = shown_tabs.iter().position(|k| *k == tab).unwrap_or(0);
        let bar = TabBar::new("resp-tabs")
            .underline()
            .small()
            .selected_index(selected)
            .children(labels.into_iter().map(|l| Tab::new().child(l)))
            .on_click(cx.listener(move |this, ix: &usize, w, cx| {
                if let Some(kind) = shown_tabs.get(*ix) {
                    this.pick_resp_tab(*kind, w, cx);
                }
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .child(bar)
            .children(self.body_tools(cx))
    }

    /// Wrap, Raw / Pretty / Preview and Find, over a body shown as text.
    fn body_tools(&self, cx: &mut Context<Self>) -> Option<Div> {
        let v = view(&self.wb)?;
        if self.wb.resp_tab != RespTab::Body || v.head.bytes.is_some() || v.held.is_some() {
            return None;
        }
        let svg = external_type(&v.head) == Some("svg");
        let mut row = div().flex().items_center().gap_1();
        if !v.preview {
            let key = key_text(cx, "cmd-f", "ctrl-f");
            row = row.child(
                tool("resp-find", IconName::Search, tf("Find ({})", &[&key]))
                    .selected(v.find.open)
                    .on_click(cx.listener(|this, _, w, cx| this.toggle_find(w, cx))),
            );
        }
        if v.other.is_some() || svg {
            let seg = |id: &'static str, label: &'static str, on: bool| {
                Button::new(id).ghost().xsmall().label(label).selected(on)
            };
            row = row.child(
                seg("resp-raw", t("Raw"), !v.pretty && !v.preview)
                    .tooltip(t("As received"))
                    .on_click(cx.listener(|this, _, w, cx| this.show_as(Some(false), w, cx))),
            );
            if v.other.is_some() {
                row = row.child(
                    seg("resp-pretty", t("Pretty"), v.pretty && !v.preview)
                        .on_click(cx.listener(|this, _, w, cx| this.show_as(Some(true), w, cx))),
                );
            }
            if svg {
                row = row.child(
                    seg("resp-preview", t("Preview"), v.preview)
                        .on_click(cx.listener(|this, _, w, cx| this.show_as(None, w, cx))),
                );
            }
        }
        if !v.preview {
            row = row.child(
                Button::new("resp-wrap")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::TextWrap))
                    .accessibility_label(t("Wrap"))
                    .selected(self.wb.wrap_response)
                    .tooltip(t("Wrap long lines"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.wrap_response = !this.wb.wrap_response;
                        this.wb.save_state();
                        this.sync(w, cx);
                        cx.notify();
                    })),
            );
        }
        Some(row)
    }

    fn tests_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(shown) = &self.wb.response else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        if shown.tests.is_empty() {
            return named(
                "tests-none",
                t("No tests ran. Add checks in the Asserts tab, or pm.test(…) in the Post-response script."),
            )
            .p_3()
            .text_sm()
            .text_color(muted)
            .into_any_element();
        }
        let passed = shown.tests.iter().filter(|t| t.passed).count();
        let failed = shown.tests.len() - passed;
        let only = self.resp.tests_only;
        let filters = [
            (None, tf("All ({})", &[&shown.tests.len()])),
            (Some(true), tf("Passed ({})", &[&passed])),
            (Some(false), tf("Failed ({})", &[&failed])),
        ];
        let filters = filters.into_iter().enumerate().map(|(i, (pick, label))| {
            Button::new(("tests-only", i))
                .ghost()
                .xsmall()
                .label(label)
                .selected(only == pick)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.resp.tests_only = pick;
                    cx.notify();
                }))
        });
        let rows = (shown.tests.iter().enumerate())
            .filter(|(_, t)| only.is_none_or(|p| t.passed == p))
            .map(|(i, t)| {
                let (badge, color) = match t.passed {
                    true => ("PASS", GREEN),
                    false => ("FAIL", RED),
                };
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .font_family("monospace")
                                    .font_semibold()
                                    .text_color(theme::color(color))
                                    .child(badge),
                            )
                            .child(named(("test", i), t.name.clone())),
                    )
                    .children(t.error.as_ref().map(|e| {
                        div()
                            .font_family("monospace")
                            .text_color(muted)
                            .child(e.clone())
                    }))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .text_sm()
            .child(div().flex().gap_1().children(filters))
            .child(
                div()
                    .id("tests-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(rows),
            )
            .into_any_element()
    }

    fn lines_tab(id: &'static str, lines: impl IntoIterator<Item = String>) -> AnyElement {
        div()
            .id(id)
            .size_full()
            .overflow_scroll()
            .px_3()
            .py_2()
            .text_sm()
            .font_family("monospace")
            .children(
                lines
                    .into_iter()
                    .map(|l| div().whitespace_nowrap().child(l)),
            )
            .into_any_element()
    }

    fn headers_tab(v: &View, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let row = |k: AnyElement, v: AnyElement| {
            (div().flex().gap_3())
                .child(div().w(px(200.)).flex_none().child(k))
                .child(div().flex_1().min_w_0().child(v))
        };
        let rows = v.head.headers.iter().enumerate().map(|(i, (k, val))| {
            row(
                div().font_semibold().child(k.clone()).into_any_element(),
                named(("header", i), val.clone()).into_any_element(),
            )
        });
        div()
            .id("resp-headers")
            .size_full()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .text_sm()
            .flex()
            .flex_col()
            .gap_1()
            .child(row(
                div().text_color(muted).child(t("Name")).into_any_element(),
                div().text_color(muted).child(t("Value")).into_any_element(),
            ))
            .children(rows)
            .into_any_element()
    }

    fn cookies_tab(v: &View) -> AnyElement {
        let titles = [
            t("Name"),
            t("Value"),
            t("Domain"),
            t("Path"),
            t("Expires"),
            t("Flags"),
        ];
        let cell = |text: String| div().w(px(150.)).flex_none().truncate().child(text);
        let rows = v.cookies.iter().enumerate().map(|(i, c)| {
            let expires = c.expires.clone().unwrap_or_else(|| t("Session").into());
            div()
                .id(("cookie", i))
                .aria_label(c.name.clone())
                .test_support()
                .flex()
                .gap_2()
                .children(
                    [&c.name, &c.value, &c.domain, &c.path, &expires, &c.flags]
                        .into_iter()
                        .enumerate()
                        .map(move |(j, text)| {
                            named(("cookie-cell", i * 6 + j), text.clone())
                                .w(px(150.))
                                .flex_none()
                                .truncate()
                        }),
                )
        });
        div()
            .id("resp-cookies")
            .size_full()
            .overflow_scroll()
            .px_3()
            .py_2()
            .text_sm()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .font_semibold()
                    .children(titles.map(|title| cell(title.into()))),
            )
            .children(rows)
            .into_any_element()
    }

    fn held_body(&self, v: &View, cx: &mut Context<Self>) -> AnyElement {
        div()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .child(named(
                "resp-held",
                tf(
                    "This body is {}: showing it takes a moment and a lot of memory.",
                    &[&human_size(v.raw_size)],
                ),
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("resp-reveal")
                            .small()
                            .label(t("Show anyway"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.act(
                                    |wb| view_mut(wb).into_iter().for_each(|v| v.reveal()),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("resp-save-held")
                            .small()
                            .label(t("Save to file…"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.act(|wb| wb.ask_save_body(), w, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn tab_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(shown) = &self.wb.response else {
            return div().into_any_element();
        };
        match (self.wb.resp_tab, &shown.result) {
            (RespTab::Tests, _) => self.tests_tab(cx),
            (RespTab::Console, _) => Self::lines_tab("resp-console", shown.logs.clone()),
            (_, Err(e)) => Self::lines_tab("resp-error", e.lines().map(str::to_owned)),
            (RespTab::Headers, Ok(v)) => Self::headers_tab(v, cx),
            (RespTab::Cookies, Ok(v)) => Self::cookies_tab(v),
            (RespTab::Timeline, Ok(v)) => Self::lines_tab(
                "resp-timeline",
                v.head.timeline().lines().map(str::to_owned),
            ),
            (_, Ok(v)) if v.head.bytes.is_some() || v.preview => self.picture(v, cx),
            (_, Ok(v)) if v.held.is_some() => self.held_body(v, cx),
            (_, Ok(v)) => {
                let editor = Editor::new(&self.response)
                    .readonly(true)
                    .bordered(false)
                    .size_full();
                let shown = match v.json && v.pretty && v.unfiltered.is_none() {
                    true => self.with_picks(v, editor, cx),
                    false => editor.into_any_element(),
                };
                crate::varfield::response_body(&self.response, shown)
            }
        }
    }

    /// The body with a `+` left of each line holding a value, shown on the line under the
    /// pointer: it filters to that value's path.
    fn with_picks(&self, v: &View, editor: Editor, cx: &mut Context<Self>) -> AnyElement {
        const PICK: f32 = 16.;
        let state = self.response.read(cx);
        let key = (state.visible_row_range(), state.scroll_offset().y);
        let area = self.resp.picks_area.get();
        let top = area.top();
        let map = state.display_map();
        let mut lines: Vec<usize> = (key.0.clone().unwrap_or_default())
            .map(|row| map.display_row_to_buffer_line(row))
            .collect();
        lines.dedup();
        let rows: Vec<(usize, Bounds<Pixels>)> = (lines.into_iter())
            .filter(|&line| {
                let end = v.line_starts.get(line + 1).copied().unwrap_or(v.text.len());
                let text = v
                    .text
                    .get(v.line_starts[line]..end)
                    .unwrap_or("")
                    .trim_start();
                line > 0 && !text.starts_with(['}', ']'])
            })
            .filter_map(|line| Some((line, state.row_bounds(line)?)))
            .filter(|(_, row)| row.top() >= area.top() && row.bottom() <= area.bottom())
            .collect();
        let hovered = self.resp.pick_row;
        let picks = rows.iter().map(|&(line, row)| {
            div()
                .absolute()
                .left_0()
                .top(row.top() - top)
                .h(row.size.height)
                .flex()
                .items_center()
                .when(hovered != Some(line), |d| d.opacity(0.))
                .child(
                    Button::new(("json-pick", line))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .accessibility_label(t("Filter to this value"))
                        .tooltip(t("Filter to this value"))
                        .on_click(cx.listener(move |this, _, w, cx| this.pick_value(line, w, cx))),
                )
        });
        let spans: Vec<(usize, Pixels, Pixels)> = (rows.iter())
            .map(|(l, b)| (*l, b.top(), b.bottom()))
            .collect();
        let (body, view, laid) = (
            self.response.clone(),
            cx.entity(),
            self.resp.picks_area.clone(),
        );
        div()
            .id("json-picks")
            .relative()
            .size_full()
            .pl(px(PICK))
            .overflow_hidden()
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let y = e.position.y;
                let row = (spans.iter())
                    .find(|(_, t, b)| *t <= y && y < *b)
                    .map(|s| s.0);
                if row != this.resp.pick_row {
                    this.resp.pick_row = row;
                    cx.notify();
                }
            }))
            .child(editor)
            .children(picks)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        // Laid out after the rows were placed: placed again on the next frame.
                        let state = body.read(cx);
                        let now = (state.visible_row_range(), state.scroll_offset().y);
                        if now != key || laid.replace(bounds) != bounds {
                            let view = view.clone();
                            cx.defer(move |cx| view.update(cx, |_, cx| cx.notify()));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }

    fn pick_value(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = view_mut(&mut self.wb) else {
            return;
        };
        let Some(path) = json_path_at(&v.text, &v.line_starts, line) else {
            return;
        };
        v.filter = path;
        v.apply_filter();
        let applied = (v.filter_error.is_empty()).then(|| v.applied.clone());
        if let Some(applied) = applied {
            remember(&mut self.wb.recent_filters, &applied);
            self.wb.save_state();
        }
        self.resp.pick_row = None;
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn response_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        if let Some(started) = self.pending_since() {
            // No spinner: a count of seconds needs a frame a second, not every frame.
            let secs = format!("{:.0}", started.elapsed().as_secs_f32());
            return div()
                .size_full()
                .p_3()
                .text_sm()
                .child(named("resp-sending", tf("Sending… {} s", &[&secs])))
                .into_any_element();
        }
        if self.wb.load.is_some() {
            return self.load_pane(cx);
        }
        let past = self.wb.ws.responses(&open.path);
        if self.wb.response.is_none() {
            let key = key_text(cx, "cmd-enter", "ctrl-enter");
            let keys = [
                (t("Send request"), key.clone()),
                (t("Save changes"), key_text(cx, "cmd-s", "ctrl-s")),
                (t("New request"), key_text(cx, "cmd-n", "ctrl-n")),
                (t("Duplicate"), key_text(cx, "cmd-d", "ctrl-d")),
                (t("Find in the response"), key_text(cx, "cmd-f", "ctrl-f")),
            ];
            let mono = cx.theme().mono_font_family.clone();
            let shortcuts = keys.into_iter().enumerate().map(|(i, (what, keys))| {
                div()
                    .flex()
                    .gap_4()
                    .child(div().w(px(180.)).flex_none().child(what))
                    .child(named(("shortcut-key", i), keys).font_family(mono.clone()))
            });
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap_3()
                .px_3()
                .pt_2()
                .text_sm()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    named(
                                        "resp-empty",
                                        tf("Press Send or {} to see the response.", &[&key]),
                                    )
                                    .text_color(muted),
                                )
                                .children(self.past_menu(&past, cx)),
                        )
                        .child(self.fold_button(cx)),
                )
                .child(
                    div()
                        .id("resp-shortcuts")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_color(muted)
                        .children(shortcuts),
                )
                .into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.response_bar(&past, cx))
            .child(self.tabs_row(cx))
            .children(self.find_bar(cx))
            .children(self.filter_bar(cx))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(div().flex_1().min_h_0().child(self.tab_body(cx)))
            .into_any_element()
    }
}
