use apitool_core::i18n::{t, tf};
use std::collections::HashMap;

use apitool_core::model::{KeyValue, Request, Settings, Source};
use apitool_core::workbench::editor::{rows_above, source_label};
use apitool_core::workbench::palette::ORANGE;
use apitool_core::workbench::tabs::FolderTab;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::auth::{AuthEvent, AuthForm};
use crate::docs_tab::{DocsEvent, DocsForm};
use crate::kv::{KvEvent, KvTable};
use crate::req_settings::{SettingsEvent, SettingsForm};
use crate::response::corner_dot;
use crate::scripts::{ScriptsEvent, ScriptsForm};
use crate::theme;
use crate::window::ApiWindow;

/// The folder page's tables, showing the page in front.
pub(crate) struct FolderFields {
    pub vars: Entity<KvTable>,
    pub params: Entity<KvTable>,
    pub headers: Entity<KvTable>,
    pub auth: Entity<AuthForm>,
    pub scripts: Entity<ScriptsForm>,
    pub settings: Entity<SettingsForm>,
    pub docs: Entity<DocsForm>,
    _subscriptions: Vec<Subscription>,
}

impl FolderFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let vars = cx.new(|cx| KvTable::new("folder-vars", true, window, cx));
        let params = cx.new(|cx| KvTable::new("folder-params", true, window, cx));
        let headers = cx.new(|cx| KvTable::new("folder-headers", true, window, cx));
        let auth = cx.new(|_| AuthForm::new("folder-auth"));
        let scripts = cx.new(|cx| ScriptsForm::new("folder-scripts", window, cx));
        let settings = cx.new(|_| SettingsForm::new("folder-settings"));
        let docs = cx.new(|cx| DocsForm::new("folder-docs", window, cx));
        let edit = |part: fn(&mut apitool_core::model::Folder) -> &mut Vec<KeyValue>| {
            move |this: &mut ApiWindow,
                  table: &Entity<KvTable>,
                  _: &KvEvent,
                  _: &mut Window,
                  cx: &mut Context<ApiWindow>| {
                let rows = table.read(cx).rows(cx);
                let at = this.wb.folder_at;
                if let Some(ed) = this.wb.folders.get_mut(at) {
                    *part(&mut ed.folder) = rows;
                }
                this.folder_inherited(cx);
                cx.notify();
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&vars, window, edit(|f| &mut f.vars)),
            cx.subscribe_in(&params, window, edit(|f| &mut f.scope.params)),
            cx.subscribe_in(&headers, window, edit(|f| &mut f.scope.headers)),
            cx.subscribe_in(&auth, window, |this, form, event, _, cx| {
                if let AuthEvent::Changed = event {
                    let auth = form.read(cx).auth.clone();
                    if let Some(ed) = this.wb.folders.get_mut(this.wb.folder_at) {
                        ed.folder.scope.auth = auth;
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&scripts, window, |this, form, event, _, cx| {
                match event {
                    ScriptsEvent::Changed => {
                        let (pre, tests) = form.read(cx).scripts(cx);
                        if let Some(ed) = this.wb.folders.get_mut(this.wb.folder_at) {
                            (ed.folder.scope.pre_request, ed.folder.scope.tests) = (pre, tests);
                        }
                    }
                    ScriptsEvent::Tab => this.wb.script_tab = form.read(cx).tab,
                    ScriptsEvent::SchemaTest => {}
                }
                cx.notify();
            }),
            cx.subscribe_in(&settings, window, |this, form, event, window, cx| {
                if let SettingsEvent::Changed = event {
                    let own = form.read(cx).own.clone();
                    if let Some(ed) = this.wb.folders.get_mut(this.wb.folder_at) {
                        ed.folder.scope.settings = own;
                    }
                    this.sync_folder(window, cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&docs, window, |this, form, _: &DocsEvent, _, cx| {
                let text = form.read(cx).value(cx);
                if let Some(ed) = this.wb.folders.get_mut(this.wb.folder_at) {
                    ed.folder.description = text;
                }
                cx.notify();
            }),
        ];
        Self {
            vars,
            params,
            headers,
            auth,
            scripts,
            settings,
            docs,
            _subscriptions: subscriptions,
        }
    }
}

const TABS: [FolderTab; 7] = [
    FolderTab::Vars,
    FolderTab::Params,
    FolderTab::Headers,
    FolderTab::Auth,
    FolderTab::Scripts,
    FolderTab::Settings,
    FolderTab::Docs,
];

impl ApiWindow {
    /// A folder page is in front of the request tabs.
    pub(crate) fn folder_in_front(&self) -> bool {
        self.wb.folder_shown && self.wb.folder_editor().is_some()
    }

    /// The runner is in front of the request tabs.
    pub(crate) fn runner_in_front(&self) -> bool {
        self.wb.runner_shown && self.wb.runner.is_some()
    }

    pub(crate) fn sync_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.wb.folder_editor() else {
            return;
        };
        let f = &ed.folder;
        let (vars, params, headers) = (
            f.vars.clone(),
            f.scope.params.clone(),
            f.scope.headers.clone(),
        );
        let scope = ed.vars(&self.wb.globals, &self.wb.vars);
        let ui = &self.folder_ui;
        ui.vars.update(cx, |t, cx| t.set_rows(&vars, window, cx));
        ui.vars.update(cx, |t, cx| t.set_vars(Some(scope), cx));
        ui.params
            .update(cx, |t, cx| t.set_rows(&params, window, cx));
        ui.headers
            .update(cx, |t, cx| t.set_rows(&headers, window, cx));
        let (scope, parent) = (&f.scope, &ed.parent);
        let (tab, timeout) = (self.wb.script_tab, self.wb.network.timeout_secs);
        ui.auth.update(cx, |form, cx| {
            form.set(
                &scope.auth,
                "",
                parent.auth.as_ref(),
                HashMap::new(),
                window,
                cx,
            )
        });
        let scripts = (scope.pre_request.as_str(), scope.tests.as_str());
        ui.scripts.update(cx, |form, cx| {
            form.set(scripts, tab, parent, false, window, cx)
        });
        let every = Request {
            method: "*".into(),
            settings: scope.settings.clone(),
            inherited: parent.clone(),
            ..Default::default()
        };
        ui.settings
            .update(cx, |form, cx| form.set(&every, timeout, window, cx));
        ui.docs
            .update(cx, |form, cx| form.set(&f.description, window, cx));
        self.folder_inherited(cx);
    }

    fn folder_inherited(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.wb.folder_editor() else {
            return;
        };
        let (f, ui) = (&ed.folder, &self.folder_ui);
        let above = |rows: Vec<&(Source, KeyValue)>| -> Vec<(String, KeyValue)> {
            (rows.into_iter())
                .map(|(from, kv)| (source_label(from), kv.clone()))
                .collect()
        };
        let above_params = above(rows_above(&ed.parent.params, &f.scope.params, false));
        let above_headers = above(rows_above(&ed.parent.headers, &f.scope.headers, true));
        ui.params
            .update(cx, |t, cx| t.set_inherited(above_params, cx));
        ui.headers
            .update(cx, |t, cx| t.set_inherited(above_headers, cx));
    }

    fn folder_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    /// The chips of the pages that stand in front of the request tabs: each folder page,
    /// then the runner.
    pub(crate) fn page_chips(&self, cx: &mut Context<Self>) -> Option<Div> {
        let capture = self.capture_chip(cx);
        if self.wb.folders.is_empty() && self.wb.runner.is_none() && capture.is_none() {
            return None;
        }
        let collections = self.wb.ws.collections();
        let lit_folder = self.folder_in_front() && !self.runner_in_front();
        let muted = cx.theme().muted_foreground;
        let chip = |id: ElementId, lit: bool, label: String, unsaved: bool| {
            div()
                .id(id)
                .role(Role::Button)
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .text_sm()
                .cursor_pointer()
                .when(lit, |c| c.bg(cx.theme().secondary).font_semibold())
                .when(!lit, |c| c.text_color(muted))
                .child(
                    div()
                        .relative()
                        .child(label)
                        .when(unsaved, |c| c.child(corner_dot(theme::color(ORANGE)))),
                )
        };
        let folders = self.wb.folders.iter().enumerate().map(|(i, ed)| {
            let label = match ed.dir.parent() == Some(&collections) {
                true => tf("Collection: {}", &[&ed.name]),
                false => tf("Folder: {}", &[&ed.name]),
            };
            let lit = lit_folder && i == self.wb.folder_at;
            div()
                .flex()
                .items_center()
                .child(
                    chip(("folder-chip", i).into(), lit, label, ed.folder != ed.saved)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.wb.tree_folder = Some(this.wb.folders[i].dir.clone());
                            this.wb.folder_at = i;
                            (
                                this.wb.folder_shown,
                                this.wb.runner_shown,
                                this.wb.capture_shown,
                            ) = (true, false, false);
                            this.folder_changed(window, cx);
                        }))
                        .test_support(),
                )
                .child(
                    Button::new(("folder-chip-close", i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Close the folder settings"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.wb.close_folder_page(i);
                            this.folder_changed(window, cx);
                        })),
                )
        });
        let runner = self.wb.runner.as_ref().map(|view| {
            let label = tf("Run: {}", &[&view.title]);
            div()
                .flex()
                .items_center()
                .child(
                    chip("runner-chip".into(), self.runner_in_front(), label, false)
                        .on_click(cx.listener(|this, _, window, cx| {
                            (
                                this.wb.runner_shown,
                                this.wb.capture_shown,
                                this.wb.folder_shown,
                            ) = (true, false, false);
                            this.folder_changed(window, cx);
                        }))
                        .test_support(),
                )
                .child(
                    Button::new("runner-chip-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Close the runner"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.close_runner();
                            this.folder_changed(window, cx);
                        })),
                )
        });
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(folders)
                .children(capture)
                .children(runner),
        )
    }

    /// The folder page in front: what a folder gives every request below it.
    pub(crate) fn folder_page(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ed = self.wb.folder_editor()?;
        let collections = self.wb.ws.collections();
        let muted = cx.theme().muted_foreground;
        let f = &ed.folder;
        let count = |list: &[KeyValue]| {
            list.iter()
                .filter(|r| r.enabled && !r.key.is_empty())
                .count()
        };
        let counted = |n: usize, label: &str| match n {
            0 => label.to_owned(),
            n => format!("{label} ({n})"),
        };
        let scope = &f.scope;
        let set = [
            false,
            false,
            false,
            !scope.auth.is_unset(),
            !scope.pre_request.trim().is_empty() || !scope.tests.trim().is_empty(),
            Settings::FIELDS
                .iter()
                .any(|field| scope.settings.owns(field)),
            !f.description.trim().is_empty(),
        ];
        let labels = [
            counted(count(&f.vars), t("Variables")),
            counted(count(&scope.params), t("Params")),
            counted(count(&scope.headers), t("Headers")),
            t("Auth").to_owned(),
            t("Scripts").to_owned(),
            t("Settings").to_owned(),
            t("Docs").to_owned(),
        ];
        let tabs = div().flex().flex_wrap().gap_1().children(
            (TABS.iter().zip(labels).zip(set).enumerate()).map(|(i, ((tab, label), set))| {
                let tab = *tab;
                Button::new(("folder-tab", i))
                    .small()
                    .label(match set {
                        true => format!("{label} •"),
                        false => label,
                    })
                    .selected(tab == ed.tab)
                    .toggled(tab == ed.tab)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let at = this.wb.folder_at;
                        if let Some(ed) = this.wb.folders.get_mut(at) {
                            ed.tab = tab;
                        }
                        this.folder_changed(window, cx);
                    }))
            }),
        );
        let note = |text: &str| div().text_sm().text_color(muted).child(text.to_owned());
        let body = match ed.tab {
            FolderTab::Vars => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(note(t(
                    "Above environments: a folder variable wins over an environment \
                     variable with the same name, an inner folder's over an outer \
                     one's. Keep secrets in a secret environment.",
                )))
                .child(self.folder_ui.vars.clone()),
            FolderTab::Params => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.folder_ui.params.clone())
                .child(note(t(
                    "Added to the query of every request below, unless it has a param of the \
                     same name. Not for gRPC or MQTT.",
                ))),
            FolderTab::Headers => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.folder_ui.headers.clone())
                .child(note(t(
                    "Sent with every request below, unless it has a header of the same name; an \
                     unchecked one keeps it out. Its auth's header and a form's Content-Type win \
                     too. Not for MQTT.",
                ))),
            tab => self.folder_scope_tab(tab, cx),
        };
        let dirty = ed.folder != ed.saved;
        let collection = ed.dir.parent() == Some(&collections);
        let footer = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .when(!ed.error.is_empty(), |col| {
                col.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(ed.error.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("folder-save")
                            .primary()
                            .label(t("Save"))
                            .disabled(!dirty)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.save_folder_editor();
                                this.folder_changed(window, cx);
                            })),
                    )
                    .child(
                        Button::new("folder-discard")
                            .label(t("Discard changes"))
                            .disabled(!dirty)
                            .when(ed.confirm_discard, |b| b.danger())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.discard_folder_edits();
                                this.folder_changed(window, cx);
                            })),
                    ),
            );
        let page = div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(collection, |row| {
                                row.child(Icon::new(Lucide::Layers).text_color(muted))
                            })
                            .child(div().text_lg().font_semibold().child(match collection {
                                true => tf("Collection: {}", &[&ed.name]),
                                false => tf("Folder: {}", &[&ed.name]),
                            })),
                    )
                    .child(note(t(
                        "Shared by every request in this folder and its subfolders. \
                         Written to its .folder.toml, for git.",
                    )))
                    .child(tabs),
            )
            .child(
                div()
                    .id("folder-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(body),
            )
            .child(footer);
        Some(page.into_any_element())
    }

    fn folder_scope_tab(&self, tab: FolderTab, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let note = |text: &str| {
            div()
                .text_sm()
                .text_color(muted)
                .test_text(text.to_owned())
                .child(text.to_owned())
        };
        let ui = &self.folder_ui;
        let col = div().size_full().flex().flex_col().gap_2();
        match tab {
            FolderTab::Auth => col
                .child(ui.auth.clone())
                .child(note(t("Requests set to \"Inherit from parent\" use this."))),
            FolderTab::Scripts => col.child(ui.scripts.clone()),
            FolderTab::Settings => col
                .child(note(t(
                    "For every request below that doesn't set its own; each kind of request \
                     uses the ones that apply to it.",
                )))
                .child(ui.settings.clone()),
            FolderTab::Docs => col.child(ui.docs.clone()),
            _ => col,
        }
    }
}
