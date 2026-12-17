use apitool_core::i18n::{t, tf};
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use apitool_core::workbench::vars::clip;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::window::ApiWindow;

impl ApiWindow {
    pub(crate) fn open_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.cookie_manager = true;
        self.sync(window, cx);
        cx.notify();
    }

    fn close_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.cookie_manager = false;
        self.sync(window, cx);
        cx.notify();
    }

    /// The cookie jar, over the window while `wb.cookie_manager`.
    pub(crate) fn cookie_modal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.wb.cookie_manager {
            return None;
        }
        let rows = self.wb.cookies.rows();
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let mut list = div().flex().flex_col().gap_1();
        let mut domain = "";
        for (i, r) in rows.iter().enumerate() {
            if r.domain != domain {
                list = list.child(
                    div()
                        .pt_1()
                        .text_sm()
                        .font_semibold()
                        .child(r.domain.clone()),
                );
                domain = &r.domain;
            }
            let expires = r.expires.as_deref().unwrap_or(t("Session"));
            let meta = match r.flags.is_empty() {
                true => format!("{} · {expires}", r.path),
                false => format!("{} · {expires} · {}", r.path, r.flags),
            };
            let row = r.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        Button::new(("cookie-delete", i))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Delete)
                            .tooltip(t("Delete"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.wb.delete_cookie(&row);
                                this.sync(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(div().font_family(mono.clone()).child(format!(
                        "{}={}",
                        r.name,
                        clip(&r.value, 60)
                    )))
                    .child(div().text_color(muted).child(meta)),
            );
        }
        let note = match rows.is_empty() {
            true => t("No cookies yet. Set-Cookie responses fill the jar."),
            false => t("Sent back to matching URLs, unless a request sets its own Cookie header."),
        };
        let footer = div()
            .flex()
            .items_center()
            .child(
                Button::new("cookies-close")
                    .label(t("Close"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_cookies(window, cx))),
            )
            .child(div().flex_1())
            .when(!rows.is_empty(), |row| {
                row.child(
                    Button::new("cookies-clear")
                        .danger()
                        .label(t("Clear all"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.dialog = Some(Dialog::Confirm(Doomed::Cookies));
                            this.sync(window, cx);
                            cx.notify();
                        })),
                )
            });
        let card = Self::card(cx)
            .w(px(560.))
            .child(div().text_lg().font_semibold().child(t("Cookies")))
            .child(div().text_sm().text_color(muted).child(note))
            .when(!rows.is_empty(), |card| {
                card.child(
                    div()
                        .id("cookie-list")
                        .test_support()
                        .max_h(px(400.))
                        .overflow_y_scroll()
                        .child(list),
                )
            })
            .child(footer);
        Some(self.modal_overlay(
            "cookies",
            card,
            |this, window, cx| this.close_cookies(window, cx),
            |_, _, _| {},
            cx,
        ))
    }

    /// Clear all in the cookie jar asks first: every login goes, with no undo.
    pub(crate) fn clear_cookies_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Confirm(Doomed::Cookies)) = &self.wb.dialog else {
            return None;
        };
        let count = self.wb.cookies.rows().len();
        let card = Self::card(cx)
            .child(div().font_semibold().child(t("Clear all cookies")))
            .child(div().text_sm().child(tf(
                "Delete all {} cookies? The logins they hold end; this can't be undone.",
                &[&count],
            )))
            .child(Self::buttons(
                Button::new("confirm-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.dialog = None;
                        this.sync(window, cx);
                        cx.notify();
                    })),
                [Button::new("confirm-go")
                    .danger()
                    .label(t("Delete all cookies"))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_doomed(window, cx)))],
            ));
        Some(card)
    }

    /// Does what a `Dialog::Confirm` asked about.
    pub(crate) fn confirm_doomed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Confirm(doomed)) = self.wb.dialog.take() {
            self.wb.confirmed(doomed);
        }
        self.sync(window, cx);
        cx.notify();
    }
}
