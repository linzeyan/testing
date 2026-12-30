use std::collections::HashMap;
use std::path::PathBuf;

use apitool_core::i18n::{t, tf};
use apitool_core::model::KeyValue;
use apitool_core::model::{Auth, METHODS};
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::editor::{
    ASSERTS_HINT, VARS_HINT, added_on_send, fit_body, inherited_rows, source_label,
};
use apitool_core::workbench::palette::ORANGE;
use apitool_core::workbench::tabs::ReqTab;
use apitool_core::workbench::tabs::SettingsTab;
use apitool_core::workbench::text::{leaf_name, method_name};
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, Size,
    StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kv::{KvEvent, KvTable};
use crate::response::corner_dot;
use crate::theme;
use crate::window::ApiWindow;

impl ApiWindow {
    pub fn pick_method(&mut self, method: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.wb.open {
            open.draft.method = method.to_owned();
            if fit_body(&mut open.draft) {
                self.wb.req_tab = ReqTab::Body;
            }
        }
        self.sync(window, cx);
        cx.notify();
    }

    pub fn pick_req_tab(&mut self, tab: ReqTab, cx: &mut Context<Self>) {
        self.wb.req_tab = tab;
        cx.notify();
    }

    pub(crate) fn params_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.params = rows;
            open.draft.url_from_params();
            let url = open.draft.url.clone();
            self.url.update(cx, |u, cx| u.set_value(url, window, cx));
        }
        self.sync_inherited(cx);
        cx.notify();
    }

    pub(crate) fn path_vars_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.path_vars = rows;
        }
        cx.notify();
    }

    pub(crate) fn headers_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.headers = rows;
        }
        self.sync_inherited(cx);
        cx.notify();
    }

    pub(crate) fn vars_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.response_vars = rows;
        }
        cx.notify();
    }

    pub(crate) fn asserts_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.asserts = rows;
        }
        cx.notify();
    }

    /// Puts the open draft's rows into the request tables.
    pub(crate) fn sync_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else {
            return;
        };
        let d = &open.draft;
        let (params, path_vars, headers) =
            (d.params.clone(), d.path_vars.clone(), d.headers.clone());
        let (vars, asserts) = (d.response_vars.clone(), d.asserts.clone());
        self.vars.update(cx, |t, cx| t.set_rows(&vars, window, cx));
        self.asserts
            .update(cx, |t, cx| t.set_rows(&asserts, window, cx));
        self.params
            .update(cx, |t, cx| t.set_rows(&params, window, cx));
        self.path_vars
            .update(cx, |t, cx| t.set_rows(&path_vars, window, cx));
        self.headers
            .update(cx, |t, cx| t.set_rows(&headers, window, cx));
        self.sync_inherited(cx);
        self.sync_tabs(window, cx);
    }

    fn sync_inherited(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else {
            return;
        };
        let d = &open.draft;
        let (above_params, mut above_headers) = inherited_rows(d);
        if d.method == "NATS" {
            above_headers.clear();
        }
        let label = |rows: Vec<(_, KeyValue)>| -> Vec<(String, KeyValue)> {
            (rows.into_iter())
                .map(|(from, kv)| (source_label(&from), kv))
                .collect()
        };
        let (above_params, above_headers) = (label(above_params), label(above_headers));
        self.params
            .update(cx, |t, cx| t.set_inherited(above_params, cx));
        self.headers
            .update(cx, |t, cx| t.set_inherited(above_headers, cx));
    }

    /// Puts the open draft into the Auth, Scripts, Settings, Docs and Examples tabs.
    fn sync_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else {
            return;
        };
        let d = &open.draft;
        // Only an OAuth 2.0 token is looked up by them.
        let vars = match d.auth {
            Auth::OAuth2(_) => self.wb.all_vars(),
            _ => HashMap::new(),
        };
        let json = (self.wb.response.as_ref()).is_some_and(|s| s.json_body().is_some());
        let (tab, timeout) = (self.wb.script_tab, self.wb.network.timeout_secs);
        let inherited = d.inherited.auth.as_ref();
        self.auth.update(cx, |f, cx| {
            f.set(&d.auth, &d.method, inherited, vars, window, cx)
        });
        let scripts = (d.pre_request.as_str(), d.tests.as_str());
        self.scripts.update(cx, |f, cx| {
            f.set(scripts, tab, &d.inherited, json, window, cx)
        });
        self.settings
            .update(cx, |f, cx| f.set(d, timeout, window, cx));
        self.docs
            .update(cx, |f, cx| f.set(&d.description, window, cx));
        self.examples
            .update(cx, |f, cx| f.set(&d.examples, window, cx));
    }

    fn title_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(open) = &self.wb.open else {
            return div();
        };
        let root = self.wb.ws.collections();
        let crumbs: Vec<PathBuf> = (open.path.ancestors().skip(1))
            .take_while(|d| d.starts_with(&root) && *d != root)
            .map(|d| d.to_path_buf())
            .collect();
        let muted = cx.theme().muted_foreground;
        let trail = (crumbs.iter().rev().enumerate()).flat_map(|(i, dir)| {
            let to = dir.clone();
            [
                div()
                    .id(("crumb", i))
                    .role(Role::Button)
                    .flex_none()
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(leaf_name(dir))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.wb.open_folder_editor(to.clone());
                        this.sync(window, cx);
                        cx.notify();
                    }))
                    .test_support()
                    .into_any_element(),
                (div().flex_none().text_color(muted).child("›")).into_any_element(),
            ]
        });
        // In a row too short the folders give way, the outermost first, then the name.
        let mut trail = (div().id("request-folders").test_support())
            .flex()
            .justify_end()
            .items_center()
            .gap_1()
            .min_w_0()
            .overflow_hidden()
            .children(trail);
        trail.style().flex_shrink = Some(1000.);
        let dirty = open.dirty();
        let (path, name) = (open.path.clone(), open.name());
        let more = Button::new("save-more")
            .ghost()
            .small()
            .dropdown_caret(true)
            .tooltip(t("More save options"))
            .dropdown_menu({
                let this = cx.entity().downgrade();
                move |menu, _, _| {
                    let this = this.clone();
                    menu.item(
                        PopupMenuItem::new(t("Save as…")).on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.wb.ask_save_as();
                                this.sync(window, cx);
                                cx.notify();
                            });
                        }),
                    )
                }
            });
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .pt_2()
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .overflow_hidden()
                    .when(!crumbs.is_empty(), |row| row.child(trail))
                    .child(
                        div()
                            .id("request-name")
                            .font_semibold()
                            .truncate()
                            .child(name.clone())
                            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                                if e.click_count() == 2 {
                                    let kind = NameKind::Rename(path.clone());
                                    this.wb.dialog = Some(Dialog::name(kind, name.clone()));
                                    this.sync(window, cx);
                                    cx.notify();
                                }
                            }))
                            .test_support(),
                    )
                    // After the name: before it, the name moved with the first edit.
                    .when(dirty, |row| {
                        let color = theme::color(ORANGE);
                        row.child(div().flex_none().size(px(6.)).rounded_full().bg(color))
                    }),
            )
            .when(!self.streaming(), |row| row.child(self.load_toggle(cx)))
            .child(
                Button::new("code")
                    .ghost()
                    .small()
                    .label(t("Code"))
                    .selected(self.wb.code)
                    .tooltip(t("This request as curl, Python, Go, … to copy"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wb.code = !this.wb.code;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("save")
                    .ghost()
                    .small()
                    .label(t("Save"))
                    .disabled(!dirty)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
            .child(more)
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
        let session = (self.wb.stream.as_ref())
            .filter(|s| self.wb.open.as_ref().is_some_and(|o| o.path == s.path));
        let live = session.is_some_and(|s| s.live);
        let half_close = session.is_some_and(|s| s.grpc.is_some() && s.outgoing.is_some());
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
            .child(crate::varfield::var_field(
                &self.url,
                Input::new(&self.url),
                &self.wb.all_vars(),
                &self.env_ui.url_completing,
                self.env_ui.url_focused,
                cx,
            ))
            .child(self.send_button(pending, live, half_close, cx))
            .children(self.send_more(cx))
    }

    /// Send, or Connect for a stream; while it goes on, what ends it.
    fn send_button(
        &self,
        pending: bool,
        live: bool,
        half_close: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let stop = cx.listener(move |this, _, window, cx| {
            match live {
                true => this.wb.disconnect(),
                false => this.wb.cancel(),
            }
            this.sync(window, cx);
            cx.notify();
        });
        if half_close {
            return Button::new("end-stream")
                .outline()
                .label(t("End stream"))
                .tooltip(t("Stop sending; the server can still reply"))
                .on_click(stop);
        }
        if pending || live {
            let (id, label) = match live {
                true => ("disconnect", t("Disconnect")),
                false => ("cancel", t("Cancel")),
            };
            return Button::new(id).outline().label(label).on_click(stop);
        }
        if let Some(every) = self.repeating() {
            return self.stop_repeat_button(every, cx);
        }
        let d = self.wb.open.as_ref().map(|o| &o.draft);
        let ready = d.is_some_and(|d| d.method != "GRPC" || !d.rpc.trim().is_empty());
        let label = match self.streaming() {
            true => t("Connect"),
            false => t("Send"),
        };
        Button::new("send")
            .primary()
            .label(label)
            .disabled(!ready)
            .when(!ready && d.is_some(), |b| {
                b.tooltip(t("Pick a method first (↻ asks the server for them)"))
            })
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
    }

    fn req_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let d = &open.draft;
        let shown = ReqTab::shown(d);
        let current = ReqTab::fit(self.wb.req_tab, d);
        let selected = shown.iter().position(|k| *k == current).unwrap_or(0);
        let accent = cx.theme().primary;
        let tabs = shown.iter().enumerate().map(|(ix, kind)| {
            let (label, set) = kind.label(d);
            let dot = corner_dot(accent).id(("req-tab-dot", ix));
            Tab::new().child(
                div()
                    .relative()
                    .test_text(label.clone())
                    .child(label)
                    .when(set, |tab| tab.child(dot.test_support())),
            )
        });
        let bar = TabBar::new("req-tabs")
            .underline()
            .small()
            .px_3()
            .flex_1()
            .min_w_0()
            .selected_index(selected)
            .children(tabs)
            .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                if let Some(kind) = shown.get(*ix) {
                    this.pick_req_tab(*kind, cx);
                }
            }));
        div()
            .id("req-tab-row")
            .flex()
            .items_center()
            .child(bar)
            .children(self.undefined_warning(cx))
            .test_support()
            .into_any_element()
    }

    /// What Send adds to the headers, greyed in the table's columns and folded away like
    /// Postman's hidden headers: they explain the Timeline without crowding the table.
    fn added_on_send(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = &self.wb.open.as_ref()?.draft;
        let auto = added_on_send(d, &self.wb.all_vars(), &self.wb.network);
        if auto.is_empty() {
            return None;
        }
        let open = self.auto_headers;
        let (muted, border, radius) = (
            cx.theme().muted_foreground,
            cx.theme().border,
            cx.theme().radius,
        );
        let cell = |text: String| {
            div()
                .px(Size::Small.input_px())
                .py_0p5()
                .border_1()
                .border_color(border)
                .rounded(radius)
                .text_sm()
                .text_color(muted)
                .truncate()
                .test_text(text.clone())
                .child(text)
        };
        let rows = auto
            .into_iter()
            .enumerate()
            .map(|(i, (name, value, from))| {
                let secret = from == "Auth" && !value.contains(['<', '…']);
                let shown = match secret {
                    true => "•".repeat(8),
                    false => value,
                };
                div()
                    .id(("auto-header", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(12.)).flex_none())
                    .child(div().w(px(16.)).flex_none())
                    .child(div().w(relative(0.3)).child(cell(name)))
                    .child(div().flex_1().min_w_0().child(cell(shown)))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .test_text(tf("from {}", &[&from]))
                            .child(tf("from {}", &[&from])),
                    )
                    .test_support()
            });
        let title = tf("{} added on Send", &[&rows.len()]);
        let icon = match open {
            true => IconName::ChevronDown,
            false => IconName::ChevronRight,
        };
        let head = div()
            .id("auto-headers")
            .role(Role::Button)
            .flex()
            .items_center()
            .gap_1()
            .text_sm()
            .text_color(muted)
            .cursor_pointer()
            .child(Icon::new(icon).xsmall())
            .child(title.clone())
            .on_click(cx.listener(|this, _, _, cx| {
                this.auto_headers = !this.auto_headers;
                cx.notify();
            }))
            .test_text(title)
            .test_support();
        let change = Button::new("auto-headers-change")
            .ghost()
            .xsmall()
            .label(t("Change the defaults…"))
            .tooltip(t(
                "User-Agent, Accept and Accept-Encoding for every request, in Network settings. A request's own header still wins.",
            ))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_settings(Some(SettingsTab::Network), window, cx)
            }));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(head)
                .when(open, |col| col.children(rows).child(div().child(change)))
                .into_any_element(),
        )
    }

    fn req_tab_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let d = &open.draft;
        let muted = cx.theme().muted_foreground;
        let note = |text: &str| div().text_sm().text_color(muted).child(text.to_owned());
        match ReqTab::fit(self.wb.req_tab, d) {
            ReqTab::Params => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.params.clone())
                .when(!d.path_vars.is_empty(), |col| {
                    col.child(div().text_sm().font_semibold().child(t("Path Variables")))
                        .child(self.path_vars.clone())
                })
                .into_any_element(),
            ReqTab::Headers => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.headers.clone())
                .when(d.method == "NATS", |col| {
                    col.child(note(t("Sent with every message you publish.")))
                })
                .when(d.method != "NATS", |col| {
                    col.children(self.added_on_send(cx))
                })
                .into_any_element(),
            ReqTab::Vars => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.vars.clone())
                .child(note(t(VARS_HINT)))
                .into_any_element(),
            ReqTab::Asserts => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.asserts.clone())
                .child(note(t(ASSERTS_HINT)))
                .into_any_element(),
            ReqTab::Topics => self.topics_tab(cx),
            ReqTab::Subjects => self.subjects_tab(cx),
            ReqTab::Kv => self.kv_tab(cx),
            ReqTab::Properties => self.properties_tab(cx),
            ReqTab::Auth => self.auth.clone().into_any_element(),
            ReqTab::Scripts => self.scripts.clone().into_any_element(),
            ReqTab::Settings => self.settings.clone().into_any_element(),
            ReqTab::Docs => self.docs.clone().into_any_element(),
            ReqTab::Examples => self.examples.clone().into_any_element(),
            ReqTab::Body => self.body_tab(cx),
        }
    }

    pub(crate) fn request_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.title_row(cx))
            .child(self.url_bar(cx))
            .child(self.grpc_bar(cx))
            .child(self.req_tabs(cx))
            .child(
                div()
                    .id("req-tab-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .child(self.req_tab_body(cx)),
            )
    }
}
