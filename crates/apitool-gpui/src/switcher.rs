use apitool_core::i18n::t;
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use apitool_core::workbench::switcher::{ACTIONS, Action as Act, Go, Target, hits, switch_targets};
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chrome::{
    CodePanel, EditEnv, FocusUrl, NewCollection, NextTab, PrevTab, SaveAs, SendDownload, Shortcuts,
    Switcher, Tab1, ZoomIn, ZoomOut, ZoomReset, key_of,
};
use crate::window::{
    ApiWindow, CloseTab, Duplicate, FindInResponse, ImportAny, NewRequest, Rename, ReopenTab,
    SaveRequest, SendRequest, SideBySide, ToggleResponse, ToggleSidebar,
};

/// Ctrl+K's list as named there, so the shortcut list and it read alike.
fn named(action: Act) -> &'static str {
    ACTIONS
        .iter()
        .find(|(_, a)| *a == action)
        .map_or("", |(label, _)| t(label))
}

/// Every key of the window and what it does.
fn shortcut_rows(cx: &App) -> Vec<(&'static str, String)> {
    let k = |action: &dyn Action| key_of(action, cx);
    vec![
        (t("Send request"), k(&SendRequest)),
        (t("Save changes"), k(&SaveRequest)),
        (t("Go to a request, folder or action"), k(&Switcher)),
        (t("New request"), k(&NewRequest)),
        (t("Duplicate"), k(&Duplicate)),
        (t("Select the URL"), k(&FocusUrl)),
        (t("Find in the response"), k(&FindInResponse)),
        (t("Close tab"), k(&CloseTab)),
        (t("Reopen closed tab"), k(&ReopenTab)),
        (t("Next tab"), k(&NextTab)),
        (t("Previous tab"), k(&PrevTab)),
        (t("Go to tab 1–8, the last"), format!("{}…9", k(&Tab1))),
        (t("Save as…"), k(&SaveAs)),
        (t("Send and download…"), k(&SendDownload)),
        (t("Rename"), k(&Rename)),
        (t("Code"), k(&CodePanel)),
        (t("Edit environment"), k(&EditEnv)),
        (named(Act::NewFolder), k(&NewCollection)),
        (named(Act::ImportAny), k(&ImportAny)),
        (named(Act::Sidebar), k(&ToggleSidebar)),
        (named(Act::SideBySide), k(&SideBySide)),
        (named(Act::Response), k(&ToggleResponse)),
        (t("Larger text"), k(&ZoomIn)),
        (t("Smaller text"), k(&ZoomOut)),
        (t("Default text size"), k(&ZoomReset)),
        (named(Act::Shortcuts), k(&Shortcuts)),
    ]
}

impl ApiWindow {
    fn switch_targets(&self) -> Vec<Target> {
        switch_targets(&self.wb.tree, &self.wb.ws.collections(), &self.wb.envs)
    }

    /// The switcher's rows for what's typed, and the one picked.
    fn switch_hits(&self) -> (Vec<(Target, bool)>, usize) {
        let Some(Dialog::Switch { query, selected }) = &self.wb.dialog else {
            return (Vec::new(), 0);
        };
        let targets = self.switch_targets();
        let tabs: Vec<_> = self.wb.tabs.iter().map(|t| &t.path).collect();
        let found: Vec<_> = (hits(&targets, &tabs, query).into_iter())
            .map(|(target, by_url)| (target.clone(), by_url))
            .collect();
        let at = (*selected).min(found.len().saturating_sub(1));
        (found, at)
    }

    fn switch_go(&mut self, go: Go, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.go(go);
        self.changed(window, cx);
    }

    pub(crate) fn switch_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                if let Some(Dialog::Switch { query, .. }) = &mut self.wb.dialog {
                    *query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } => {
                let (found, at) = self.switch_hits();
                if let Some(((_, _, go, _), _)) = found.into_iter().nth(at) {
                    self.switch_go(go, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Focus into the switcher, or the dialogs without a field, as each opens; back to the
    /// window as they close.
    pub(crate) fn sync_chrome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let switching = matches!(self.wb.dialog, Some(Dialog::Switch { .. }));
        let field = self.chrome.switch.clone();
        if switching && !self.chrome.switching {
            field.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        } else if !switching && field.read(cx).focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.chrome.switching = switching;
        let asking = matches!(
            self.wb.dialog,
            Some(Dialog::Shortcuts | Dialog::Sync | Dialog::Confirm(Doomed::History))
        );
        if asking && !self.question.is_focused(window) {
            window.focus(&self.question, cx);
        }
    }

    pub(crate) fn switch_card(&self, cx: &mut Context<Self>) -> Div {
        let (found, at) = self.switch_hits();
        let muted = cx.theme().muted_foreground;
        let lit = cx.theme().list_active;
        let rows = found
            .into_iter()
            .enumerate()
            .map(|(i, ((label, badge, go, url), by_url))| {
                let badge = match go {
                    Go::Request(_) => ApiWindow::method_label(&badge).into_any_element(),
                    _ => div()
                        .w(px(56.))
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(badge.clone())
                        .test_text(badge.clone())
                        .into_any_element(),
                };
                div()
                    .id(("switch-row", i))
                    .aria_label(label.clone())
                    .test_support()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .when(i == at, |row| row.bg(lit))
                    .child(badge)
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .child(label.clone())
                            .test_text(label),
                    )
                    // What it was found by.
                    .when(by_url, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(url.clone())
                                .test_text(url),
                        )
                    })
                    .on_click(cx.listener(move |this, _, w, cx| this.switch_go(go.clone(), w, cx)))
            });
        let rows: Vec<_> = rows.collect();
        let empty = rows.is_empty();
        Self::card(cx)
            .w(px(520.))
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                // Taken before the field sees them: they'd move its cursor.
                let step: isize = match e.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => return,
                };
                if let Some(Dialog::Switch { selected, .. }) = &mut this.wb.dialog {
                    *selected = selected.saturating_add_signed(step);
                }
                let (found, at) = this.switch_hits();
                if let Some(Dialog::Switch { selected, .. }) = &mut this.wb.dialog {
                    *selected = at.min(found.len().saturating_sub(1));
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(Input::new(&self.chrome.switch))
            .child(
                div()
                    .id("switch-rows")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .when(empty, |list| {
                        list.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(t("Nothing matches."))
                                .test_text(t("Nothing matches.")),
                        )
                    }),
            )
    }

    pub(crate) fn shortcuts_card(&self, cx: &mut Context<Self>) -> Div {
        let rows = shortcut_rows(cx);
        let half = rows.len().div_ceil(2);
        let muted = cx.theme().muted_foreground;
        let column = |rows: &[(&'static str, String)]| {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows.iter().map(|(what, keys)| {
                    div()
                        .flex()
                        .justify_between()
                        .gap_4()
                        .text_sm()
                        .child(div().text_color(muted).child(*what).test_text(*what))
                        .child(
                            div()
                                .font_family("monospace")
                                .child(keys.clone())
                                .test_text(keys.clone()),
                        )
                }))
        };
        Self::card(cx)
            .w(px(720.))
            .child(div().font_semibold().child(t("Keyboard shortcuts")))
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(column(&rows[..half]))
                    .child(column(&rows[half..])),
            )
            .child(Self::buttons(
                Button::new("shortcuts-close")
                    .label(t("Close"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.dialog = None;
                        this.changed(w, cx);
                    })),
                [],
            ))
    }
}
