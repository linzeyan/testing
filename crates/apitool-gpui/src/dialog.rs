use apitool_core::i18n::{t, tf};
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::named;
use crate::window::{ApiWindow, Confirm, Dismiss};

type Folders = SelectState<Vec<SharedString>>;

impl ApiWindow {
    /// Fills the name dialog's fields when it opens, and moves the focus into a dialog and
    /// back out of it.
    pub(crate) fn sync_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let naming = matches!(self.wb.dialog, Some(Dialog::Name { .. }));
        if naming && !self.naming {
            self.folders = self.wb.name_folders();
            let labels: Vec<SharedString> = (self.folders.iter())
                .map(|(label, _)| label.clone().into())
                .collect();
            let at = match &mut self.wb.dialog {
                Some(Dialog::Name { kind, .. }) => (kind.folder_mut().map(|f| f.clone()))
                    .and_then(|f| self.folders.iter().position(|(_, p)| *p == f)),
                _ => None,
            };
            self.folder.update(cx, |select, cx| {
                select.set_items(labels, window, cx);
                select.set_selected_index(at.map(IndexPath::new), window, cx);
            });
            let name = match &self.wb.dialog {
                Some(Dialog::Name { name, .. }) => name.clone(),
                _ => String::new(),
            };
            self.name.update(cx, |input, cx| {
                input.set_value(name, window, cx);
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        self.naming = naming;
        let saving = match &self.wb.dialog {
            Some(Dialog::SaveBody { path, .. }) => Some(path.clone()),
            _ => None,
        };
        if let Some(path) = saving.clone().filter(|_| !self.resp.saving) {
            self.name.update(cx, |input, cx| {
                input.set_value(path, window, cx);
                input.focus(window, cx);
            });
        }
        self.resp.saving = saving.is_some();
        let asking = matches!(
            self.wb.dialog,
            Some(
                Dialog::Unsaved(_)
                    | Dialog::Delete(_)
                    | Dialog::Upload(_)
                    | Dialog::RemoteConflict(_)
                    | Dialog::Confirm(Doomed::Cookies | Doomed::Env(_) | Doomed::Ca)
            )
        );
        if asking && !self.question.is_focused(window) {
            window.focus(&self.question, cx);
        } else if self.wb.dialog.is_none()
            && (self.question.is_focused(window)
                || self.name.read(cx).focus_handle(cx).is_focused(window))
        {
            let back =
                match self.wb.settings || self.wb.cookie_manager || self.wb.env_editor.is_some() {
                    true => &self.modal,
                    false => &self.focus,
                };
            window.focus(back, cx);
        }
    }

    pub(crate) fn name_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (event, &mut self.wb.dialog) {
            (InputEvent::Change, Some(Dialog::Name { name: text, .. }))
            | (InputEvent::Change, Some(Dialog::SaveBody { path: text, .. })) => {
                *text = input.read(cx).value().to_string();
            }
            _ => {}
        }
    }

    pub(crate) fn folder_event(
        &mut self,
        _: &Entity<Folders>,
        event: &SelectEvent<Vec<SharedString>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(Some(label)) = event else {
            return;
        };
        let picked = self
            .folders
            .iter()
            .find(|(l, _)| l.as_str() == label.as_ref());
        if let (Some((_, path)), Some(Dialog::Name { kind, .. })) = (picked, &mut self.wb.dialog)
            && let Some(folder) = kind.folder_mut()
        {
            *folder = path.clone();
        }
    }

    /// Enter in a dialog: what its main button does.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.wb.dialog {
            Some(Dialog::Unsaved(_)) => self.wb.answer_unsaved(true),
            Some(Dialog::Name { .. }) => self.env_ui.cell = self.wb.submit_name().env_cell,
            Some(Dialog::Delete(ref paths)) => {
                let paths = paths.clone();
                self.wb.delete_paths(&paths);
            }
            Some(Dialog::Confirm(
                Doomed::Cookies | Doomed::Env(_) | Doomed::Ca | Doomed::History,
            )) => {
                return self.confirm_doomed(window, cx);
            }
            Some(Dialog::Prompt { .. }) => return self.answer_prompt(window, cx),
            Some(Dialog::SaveBody { .. }) => self.wb.save_body(&self.repaint.clone()),
            _ => {}
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.dialog = None;
        self.sync(window, cx);
        cx.notify();
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.answer_unsaved(false);
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn card(cx: &App) -> Div {
        div()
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
            .max_w_full()
            .max_h_full()
    }

    pub(crate) fn buttons(cancel: Button, rest: impl IntoIterator<Item = Button>) -> Div {
        div()
            .flex()
            .justify_end()
            .gap_2()
            .child(cancel)
            .children(rest)
    }

    fn unsaved_card(&self, cx: &mut Context<Self>) -> Div {
        let name = self.wb.open.as_ref().map(|o| o.name()).unwrap_or_default();
        Self::card(cx)
            .child(div().font_semibold().child(t("Unsaved changes")))
            .child(
                div()
                    .text_sm()
                    .child(tf("Save changes to \"{}\"?", &[&name])),
            )
            .child(Self::buttons(
                Button::new("unsaved-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss(w, cx))),
                [
                    Button::new("unsaved-discard")
                        .label(t("Discard"))
                        .on_click(cx.listener(|this, _, w, cx| this.discard(w, cx))),
                    Button::new("unsaved-save")
                        .primary()
                        .label(t("Save"))
                        .on_click(cx.listener(|this, _, w, cx| this.confirm(w, cx))),
                ],
            ))
    }

    fn delete_card(&self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) -> Div {
        let (what, lines) = self.wb.delete_question(paths);
        Self::card(cx)
            .child(div().font_semibold().child(t("Delete")))
            .child(div().text_sm().child(what))
            .children(lines.into_iter().map(|line| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(line)
            }))
            .child(Self::buttons(
                Button::new("delete-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss(w, cx))),
                [Button::new("delete-confirm")
                    .danger()
                    .label(t("Delete"))
                    .on_click(cx.listener(|this, _, w, cx| this.confirm(w, cx)))],
            ))
    }

    fn upload_card(&self, ask: &apitool_core::uploads::Ask, cx: &mut Context<Self>) -> Div {
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, i: usize, text: String| {
            div()
                .flex()
                .gap_2()
                .text_sm()
                .child(div().w(px(40.)).flex_none().text_color(muted).child(label))
                .child(
                    named(("upload-value", i), text)
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone()),
                )
        };
        let files = (ask.files.iter().enumerate()).map(|(i, file)| {
            let label = if i == 0 { t("File") } else { "" };
            row(label, i + 1, apitool_core::uploads::shown(file))
        });
        Self::card(cx)
            .w(px(480.))
            .child(div().font_semibold().child(t("Use files from this computer?")))
            .child(row(t("Host"), 0, ask.host.clone()))
            .child(
                div()
                    .id("upload-files")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .children(files),
            )
            .child(div().text_sm().text_color(muted).child(t(
                "You didn't pick this here: the request names it, as an import or a script can. Once allowed, it goes to this host, or signs in there, without asking.",
            )))
            // Neither filled: Enter, which may still be down from the URL box, allows nothing.
            .child(Self::buttons(
                Button::new("upload-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss(w, cx))),
                [Button::new("upload-send")
                    .label(t("Allow"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.allow_upload();
                        this.sync(w, cx);
                        cx.notify();
                    }))],
            ))
    }

    fn name_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Name { kind, error, .. }) = &self.wb.dialog else {
            return None;
        };
        let label = |text: &'static str| div().w(px(56.)).flex_none().text_sm().child(text);
        let field = |name: &'static str, input: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(label(name))
                .child(div().flex_1().child(input))
        };
        let card = Self::card(cx)
            .child(
                div()
                    .font_semibold()
                    .child(kind.title(&self.wb.ws.collections())),
            )
            .when(!self.folders.is_empty(), |card| {
                card.child(field(
                    t("Folder"),
                    Select::new(&self.folder).into_any_element(),
                ))
            })
            .child(field(t("Name"), Input::new(&self.name).into_any_element()))
            .children(self.new_var_fields(cx))
            .when(!error.is_empty(), |card| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
            })
            .child(Self::buttons(
                Button::new("name-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss(w, cx))),
                [Button::new("name-submit")
                    .primary()
                    .label(kind.verb())
                    .on_click(cx.listener(|this, _, w, cx| this.confirm(w, cx)))],
            ));
        Some(card)
    }

    fn save_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::SaveBody {
            error, download, ..
        }) = &self.wb.dialog
        else {
            return None;
        };
        let card = Self::card(cx)
            .child(div().font_semibold().child(match download {
                true => t("Send and download"),
                false => t("Save response body"),
            }))
            .when(*download, |card| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t(
                            "A successful response goes straight to this file, however big.",
                        )),
                )
            })
            .child(Input::new(&self.name))
            .when(!error.is_empty(), |card| {
                card.child(
                    div()
                        .id("save-error")
                        .aria_label(error.clone())
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
            })
            .child(Self::buttons(
                Button::new("save-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss(w, cx))),
                [Button::new("save-submit")
                    .primary()
                    .label(if *download { t("Send") } else { t("Save") })
                    .on_click(cx.listener(|this, _, w, cx| this.confirm(w, cx)))],
            ));
        Some(card)
    }

    /// The dialog the workbench asks for, over the window. Kinds without a GPUI screen yet
    /// show nothing.
    pub(crate) fn dialog(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let card = match &self.wb.dialog {
            Some(Dialog::Unsaved(_)) => self.unsaved_card(cx),
            Some(Dialog::Name { .. }) => self.name_card(cx)?,
            Some(Dialog::Delete(paths)) => self.delete_card(paths, cx),
            Some(Dialog::RemoteConflict(_)) => self.conflict_card(cx)?,
            Some(Dialog::Confirm(Doomed::Cookies)) => self.clear_cookies_card(cx)?,
            Some(Dialog::Confirm(Doomed::Ca)) => self.ca_card(cx),
            Some(Dialog::Paste { .. }) => self.paste_card(cx)?,
            Some(Dialog::SaveBody { .. }) => self.save_card(cx)?,
            Some(Dialog::Prompt { .. }) => self.prompt_card(cx)?,
            Some(Dialog::Upload(ask)) => self.upload_card(ask, cx),
            Some(Dialog::Confirm(Doomed::Env(_))) => self.delete_env_card(cx)?,
            Some(Dialog::Switch { .. }) => self.switch_card(cx),
            Some(Dialog::Shortcuts) => self.shortcuts_card(cx),
            Some(Dialog::Sync) => self.sync_card(cx),
            Some(Dialog::Confirm(Doomed::History)) => self.clear_history_card(cx),
            _ => return None,
        };
        Some(
            div()
                .id("dialog")
                .key_context("Question")
                .track_focus(&self.question)
                .on_action(cx.listener(|this, _: &Confirm, w, cx| this.confirm(w, cx)))
                .on_action(cx.listener(|this, _: &Dismiss, w, cx| this.dismiss(w, cx)))
                .on_drop(
                    cx.listener(|this, paths: &ExternalPaths, w, cx| this.dropped(paths, w, cx)),
                )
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
