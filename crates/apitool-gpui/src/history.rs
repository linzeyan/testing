use apitool_core::i18n::{t, tf};
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use apitool_core::workbench::palette::status_rgb;
use apitool_core::workbench::text::ago;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::window::ApiWindow;

impl ApiWindow {
    pub(crate) fn history_filter_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::Change = event {
            self.wb.history_filter = input.read(cx).value().to_string();
            cx.notify();
        }
    }

    /// The sidebar's two views: the collections' tree, or what was sent.
    pub(crate) fn sidebar_views(&self, cx: &mut Context<Self>) -> Div {
        let pick = |id: &'static str, history: bool, label: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .flex_1()
                .label(label)
                .selected(self.wb.show_history == history)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wb.show_history = history;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .gap_1()
            .px_2()
            .pt_2()
            .child(pick("sidebar-collections", false, t("Collections")))
            .child(pick("sidebar-history", true, t("History")))
    }

    /// Every request sent, newest first: a click puts it back in its tab as it was sent.
    pub(crate) fn history_view(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let muted = cx.theme().muted_foreground;
        let empty = self.wb.history.is_empty();
        let rows = self.wb.history_rows();
        let nothing = rows.is_empty() && !empty;
        let rows = rows.into_iter().map(|i| {
            let e = &self.wb.history[i];
            let status = match e.status {
                0 => "ERR".to_owned(),
                s => s.to_string(),
            };
            let note = match e.body_dropped {
                true => format!("\n{}", t("Body was too large to keep")),
                false => String::new(),
            };
            let hover = format!("{}\n{} ms{note}", e.request.url, e.ms);
            div()
                .id(("history-row", i))
                .aria_label(e.display())
                .test_support()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .text_sm()
                .cursor_pointer()
                .hover(|r| r.bg(cx.theme().list_hover))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(hover.clone()).build(window, cx)
                })
                .child(ApiWindow::method_label(&e.request.method, px(40.)))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme::color(status_rgb(e.status)))
                        .child(status),
                )
                .child(div().flex_1().min_w_0().truncate().child(e.display()))
                .child({
                    let when = ago(e.at);
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(when.clone())
                        .test_text(when)
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.wb.restore_history(i);
                    this.changed(w, cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        div()
            .id("history")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_1()
            .pt_2()
            .when(!empty, |view| {
                view.child(
                    div()
                        .flex()
                        .items_center()
                        .px_2()
                        .text_xs()
                        .text_color(muted)
                        .child(
                            div()
                                .flex_1()
                                .child(t("Click to load what was sent."))
                                .test_text(t("Click to load what was sent.")),
                        )
                        // Up to 200 requests with no undo: asked first.
                        .child(
                            Button::new("history-clear")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Trash))
                                .tooltip(t("Clear history"))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.wb.dialog = Some(Dialog::Confirm(Doomed::History));
                                    this.changed(w, cx);
                                })),
                        ),
                )
                .child(
                    div().px_2().child(
                        Input::new(&self.chrome.history_filter)
                            .small()
                            .cleanable(true),
                    ),
                )
            })
            .child(
                div()
                    .id("history-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(empty, |list| {
                        list.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(muted)
                                .child(t("Requests you send show up here."))
                                .test_text(t("Requests you send show up here.")),
                        )
                    })
                    .children(rows)
                    .when(nothing, |list| {
                        list.child(
                            div()
                                .px_2()
                                .text_sm()
                                .text_color(muted)
                                .child(t("Nothing matches."))
                                .test_text(t("Nothing matches.")),
                        )
                    }),
            )
    }

    pub(crate) fn clear_history_card(&self, cx: &mut Context<Self>) -> Div {
        let count = self.wb.history.len();
        Self::card(cx)
            .child(div().font_semibold().child(t("Clear history")))
            .child({
                let ask = tf(
                    "Delete all {} requests in History? This can't be undone.",
                    &[&count],
                );
                div().text_sm().child(ask.clone()).test_text(ask)
            })
            .child(Self::buttons(
                Button::new("history-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.dialog = None;
                        this.changed(w, cx);
                    })),
                [Button::new("history-confirm")
                    .danger()
                    .label(t("Clear history"))
                    .on_click(cx.listener(|this, _, w, cx| this.confirm_doomed(w, cx)))],
            ))
    }

    /// The workspace files and the workspace both changed since they were in step: the
    /// user picks which stays.
    pub(crate) fn sync_card(&self, cx: &mut Context<Self>) -> Div {
        let root = self.wb.ws.root.display().to_string();
        let pick = |id: &'static str, label: &'static str, use_files: bool| {
            Button::new(id)
                .label(label)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.wb.resolve_files(use_files);
                    this.changed(w, cx);
                }))
        };
        Self::card(cx)
            .w(px(440.))
            .child(div().font_semibold().child(t("Workspace files changed")))
            .child(div().text_sm().child(tf(
                "The files in {} changed outside apitool (a git pull?), and so did \
                 this workspace since they were last in step. Which one should stay? \
                 The other one's changes are lost, unless git has them.",
                &[&root],
            )))
            .child(Self::buttons(
                Button::new("sync-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.dialog = None;
                        this.changed(w, cx);
                    })),
                [
                    pick("sync-keep", t("Keep this workspace"), false),
                    pick("sync-files", t("Use the files"), true).primary(),
                ],
            ))
    }
}
