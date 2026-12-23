use apitool_core::i18n::{t, tf};
use apitool_core::workbench::palette::{ORANGE, RED};
use apitool_core::workbench::response::{LIVE_FILTER_MAX, count_room, remember};
use apitool_core::workbench::tabs::RespTab;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Input, InputEvent, InputState, Position, RangeDecoration, RangeDecorationStyle,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _};
use gpui_kit::*;

use crate::response::{View, named, steady, tip, view, view_mut};
use crate::theme;
use crate::window::ApiWindow;

actions!(apitool, [CloseFind]);

/// Over a body shown as text, where find and the filter work.
fn on_text(v: &View, tab: RespTab) -> bool {
    tab == RespTab::Body && v.head.bytes.is_none() && v.held.is_none() && !v.preview
}

fn hint(v: &View) -> &'static str {
    match v.json {
        true => t("Filter: $.items[*].id"),
        false => t("Filter: //item/@id"),
    }
}

impl ApiWindow {
    pub(crate) fn find_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = view_mut(&mut self.wb) else {
            return;
        };
        match event {
            InputEvent::Change => {
                v.find.query = input.read(cx).value().to_string();
                v.find.search(&v.text);
            }
            InputEvent::PressEnter { shift, .. } => v.find.step(*shift),
            _ => return,
        }
        self.mark(cx);
        cx.notify();
    }

    fn step_find(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(v) = view_mut(&mut self.wb) {
            v.find.step(back);
        }
        self.mark(cx);
        cx.notify();
    }

    fn find_option(&mut self, which: usize, cx: &mut Context<Self>) {
        if let Some(v) = view_mut(&mut self.wb) {
            let f = &mut v.find;
            let on = [&mut f.case, &mut f.word, &mut f.regex];
            if let Some(on) = on.into_iter().nth(which) {
                *on = !*on;
            }
            v.find.search(&v.text);
        }
        self.mark(cx);
        cx.notify();
    }

    /// The Find button: opens the row, or closes it and its highlights.
    pub(crate) fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match view(&self.wb).is_some_and(|v| v.find.open) {
            true => self.close_find(window, cx),
            false => self.open_find(window, cx),
        }
    }

    /// ⌘F: the find row, ready to type in.
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.wb.resp_tab;
        let Some(v) = view_mut(&mut self.wb).filter(|v| on_text(v, tab)) else {
            return;
        };
        v.find.open = true;
        self.sync(window, cx);
        self.resp.find.update(cx, |f, cx| f.focus(window, cx));
        cx.notify();
    }

    pub(crate) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = view_mut(&mut self.wb) {
            v.find.close();
        }
        if self.resp.find.read(cx).focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.sync(window, cx);
        cx.notify();
    }

    /// The find and filter fields say what the view holds (a resend keeps both, a filter
    /// applied clears the find), and the find's hits are marked in the body.
    pub(crate) fn sync_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (query, filter, placeholder) = match view_mut(&mut self.wb) {
            Some(v) => {
                if v.find.open {
                    v.find.search(&v.text);
                }
                (v.find.query.clone(), v.filter.clone(), hint(v))
            }
            None => Default::default(),
        };
        if self.resp.find.read(cx).value() != query {
            self.resp
                .find
                .update(cx, |f, cx| f.set_value(query, window, cx));
        }
        let hint = std::mem::replace(&mut self.resp.hint, placeholder) != placeholder;
        self.resp.filter.update(cx, |f, cx| {
            if f.value() != filter {
                f.set_value(filter, window, cx);
            }
            if hint {
                f.set_placeholder(placeholder, window, cx);
            }
        });
        self.mark(cx);
    }

    /// Every hit tinted, the current one stronger and selected, which scrolls to it.
    fn mark(&mut self, cx: &mut Context<Self>) {
        let tab = self.wb.resp_tab;
        let Some(v) = view_mut(&mut self.wb) else {
            self.resp.marks.clear(cx);
            self.resp.marked = None;
            return;
        };
        let key = (v.find.open && on_text(v, tab)).then_some((
            v.find.hits.as_ptr() as usize,
            v.find.hits.len(),
            v.find.current,
        ));
        let f = &mut v.find;
        if key != self.resp.marked {
            let marks = match key {
                Some(_) => (f.hits.iter().enumerate())
                    .map(|(i, h)| {
                        let color = match i == f.current {
                            true => theme::color(ORANGE).opacity(0.6),
                            false => gpui_kit::hsla(0.14, 0.8, 0.6, 0.45),
                        };
                        RangeDecoration::new(h.clone())
                            .with_style(RangeDecorationStyle::Fill)
                            .with_color(color)
                    })
                    .collect(),
                None => Vec::new(),
            };
            self.resp.marks.set(marks, cx);
            self.resp.marked = key;
        }
        if key.is_some()
            && std::mem::take(&mut f.scroll)
            && let Some(hit) = f.hits.get(f.current).cloned()
        {
            let line = v
                .line_starts
                .partition_point(|&s| s <= hit.start)
                .saturating_sub(1);
            self.response.update(cx, |r, cx| {
                // A hit inside a folded block opens it, and only the folds around it.
                r.unfold_at(Position::new(line as u32, 0), cx);
                r.set_selected_range(hit, cx)
            });
        }
    }

    pub(crate) fn json_filter_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = view_mut(&mut self.wb) else {
            return;
        };
        match event {
            InputEvent::Change => {
                v.filter = input.read(cx).value().to_string();
                if v.filter != v.applied && v.raw_size <= LIVE_FILTER_MAX {
                    v.apply_filter();
                }
            }
            InputEvent::PressEnter { .. } => {
                if v.filter != v.applied {
                    v.apply_filter();
                }
                self.keep_filter();
            }
            // Once typing is done: applied live, every prefix of a path would be kept too.
            InputEvent::Blur => self.keep_filter(),
            InputEvent::Focus => return,
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn keep_filter(&mut self) {
        let Some(v) = view(&self.wb) else { return };
        let path = v.applied.trim().to_owned();
        if path.is_empty() || !v.filter_error.is_empty() {
            return;
        }
        let before = self.wb.recent_filters.first().cloned();
        remember(&mut self.wb.recent_filters, &path);
        if before.as_deref() != Some(path.as_str()) {
            self.wb.save_state();
        }
    }

    fn set_filter(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = view_mut(&mut self.wb) {
            v.filter = path;
            v.apply_filter();
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn toggle(
        id: &'static str,
        glyph: &'static str,
        on: bool,
        what: &'static str,
        which: usize,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .xsmall()
            .label(glyph)
            .selected(on)
            .tooltip(what)
            .on_click(cx.listener(move |this, _, _, cx| this.find_option(which, cx)))
    }

    /// Query, options, count, stepping, close; a row of its own under the tabs.
    pub(crate) fn find_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let v = view(&self.wb)?;
        let f = &v.find;
        if !f.open || !on_text(v, self.wb.resp_tab) {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let count = match (&f.error, f.count()) {
            (Some(e), _) => {
                let e: SharedString = e.clone().into();
                Some(
                    named("find-count", t("bad pattern"))
                        .text_color(theme::color(RED))
                        .tooltip(tip(e)),
                )
            }
            (None, Some(n)) => Some(named("find-count", n).text_color(muted)),
            (None, None) => None,
        };
        let step = |id: &'static str, icon: IconName, tip: String, back: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| this.step_find(back, cx)))
        };
        let prev = step(
            "find-prev",
            IconName::ArrowUp,
            tf("Previous match ({})", &[&"Shift+Enter"]),
            true,
        );
        let next = step(
            "find-next",
            IconName::ArrowDown,
            tf("Next match ({})", &[&"Enter"]),
            false,
        );
        Some(
            div()
                .key_context("ResponseFind")
                .on_action(cx.listener(|this, _: &CloseFind, w, cx| this.close_find(w, cx)))
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .py_1()
                .text_sm()
                .child(div().w(px(220.)).child(Input::new(&self.resp.find).small()))
                .child(Self::toggle(
                    "find-case",
                    t("Aa"),
                    f.case,
                    t("Match case"),
                    0,
                    cx,
                ))
                .child(Self::toggle(
                    "find-word",
                    "W",
                    f.word,
                    t("Whole word"),
                    1,
                    cx,
                ))
                .child(Self::toggle(
                    "find-regex",
                    ".*",
                    f.regex,
                    t("Regular expression"),
                    2,
                    cx,
                ))
                .child(steady(&[&count_room(f.hits.len()), t("bad pattern")]).children(count))
                .child(prev)
                .child(next)
                .child(
                    Button::new("find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Close (Esc)"))
                        .on_click(cx.listener(|this, _, w, cx| this.close_find(w, cx))),
                ),
        )
    }

    /// JSONPath or XPath over a body with a Pretty form; beside the find row, above the
    /// line, as both narrow what the body shows.
    pub(crate) fn filter_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let v = view(&self.wb)?;
        if v.other.is_none() || !on_text(v, self.wb.resp_tab) {
            return None;
        }
        let help = match v.json {
            true => {
                "JSONPath: $, .key, ['key'], [0], [-1], [*], .*, ..key, [?(@.price < 10 && @.tag == 'x')]"
            }
            false => t(
                "XPath: /a/b, //b, *, ., .., @attr, text(), [2], [last()], [@id], [@id='x'], [name='x'], [text()='x']; prefixes are ignored",
            ),
        };
        let recent = self.wb.recent_filters.clone();
        let this = cx.entity().downgrade();
        let menu = (!recent.is_empty()).then(|| {
            Button::new("filter-recent")
                .ghost()
                .xsmall()
                .icon(Icon::new(Lucide::RotateCcwClock))
                .tooltip(t("Filters used before"))
                .dropdown_menu(move |mut menu, _, _| {
                    for r in &recent {
                        let (this, r) = (this.clone(), r.clone());
                        menu = menu.item(PopupMenuItem::new(r.clone()).on_click(
                            move |_, window, cx| {
                                let r = r.clone();
                                let _ = this.update(cx, |this, cx| this.set_filter(r, window, cx));
                            },
                        ));
                    }
                    menu
                })
        });
        let note = match (v.filter_error.is_empty(), v.filter != v.applied) {
            (false, _) => {
                Some(named("filter-error", v.filter_error.clone()).text_color(theme::color(ORANGE)))
            }
            (true, true) => Some(
                named("filter-pending", t("Enter to apply"))
                    .text_color(cx.theme().muted_foreground),
            ),
            (true, false) => None,
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .py_1()
                .text_sm()
                .child(
                    div()
                        .id("filter-field")
                        .test_support()
                        .w(px(280.))
                        .tooltip(tip(help))
                        .child(Input::new(&self.resp.filter).small()),
                )
                .children(menu)
                .children((!v.filter.is_empty()).then(|| {
                    Button::new("filter-clear")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Show the whole body"))
                        .on_click(
                            cx.listener(|this, _, w, cx| this.set_filter(String::new(), w, cx)),
                        )
                }))
                .children(note),
        )
    }
}

pub(crate) fn bind(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseFind, Some("ResponseFind"))]);
}
