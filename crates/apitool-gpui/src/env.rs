use std::collections::HashMap;

use apitool_core::i18n::{t, tf};
use apitool_core::model::{DYNAMIC, KeyValue, Request, Scope};
use apitool_core::workbench::dialogs::{Dialog, Doomed, NameKind};
use apitool_core::workbench::envs::{ENV_COLORS, ScopeVar, undefined};
use apitool_core::workbench::palette::ORANGE;
use apitool_core::workbench::tabs::FolderTab;
use apitool_core::workbench::vars::clip;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::auth::{AuthEvent, AuthForm};
use crate::kv::{KvEvent, KvTable};
use crate::req_settings::{SettingsEvent, SettingsForm};
use crate::rows::rows_in_view;
use crate::scripts::{ScriptsEvent, ScriptsForm};
use crate::theme;
use crate::varfield::VarScope;
use crate::window::ApiWindow;

/// The environment editor's fields, the Variables panel's and the prompt's.
pub(crate) struct EnvFields {
    pub shared: Entity<KvTable>,
    pub secret: Entity<KvTable>,
    pub params: Entity<KvTable>,
    pub headers: Entity<KvTable>,
    pub auth: Entity<AuthForm>,
    pub scripts: Entity<ScriptsForm>,
    pub settings: Entity<SettingsForm>,
    /// The editor the fields were filled for: `Some(None)` the globals.
    editing: Option<Option<String>>,
    /// The cell to type in once the editor opens.
    pub cell: Option<(usize, usize)>,
    /// Secret values show, in the editor and the Variables panel alike, for the session.
    pub secrets_shown: bool,
    /// The environment list is open.
    pub picking: bool,
    /// The Variables panel's editable values: scope (`None` the globals), name, value as
    /// shown, and its field.
    pub quick: Vec<(Option<String>, String, String, Entity<InputState>)>,
    /// The prompt dialog's value fields.
    pub prompts: Vec<Entity<InputState>>,
    pub url_completing: crate::varfield::Completing,
    /// The URL bar has the focus, as of this frame.
    pub url_focused: bool,
}

const TABS: [FolderTab; 6] = [
    FolderTab::Vars,
    FolderTab::Params,
    FolderTab::Headers,
    FolderTab::Auth,
    FolderTab::Scripts,
    FolderTab::Settings,
];

impl EnvFields {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<ApiWindow>,
    ) -> (Self, Vec<Subscription>) {
        let mut table = |id: &'static str, cx: &mut Context<ApiWindow>| {
            cx.new(|cx| KvTable::new(id, false, window, cx))
        };
        let (shared, secret) = (table("env-shared", cx), table("env-secret", cx));
        let (params, headers) = (table("env-params", cx), table("env-headers", cx));
        let auth = cx.new(|_| AuthForm::new("env-auth"));
        let scripts = cx.new(|cx| ScriptsForm::new("env", window, cx));
        let settings = cx.new(|_| SettingsForm::new("env-settings"));
        let edit = |part: fn(&mut ApiWindow) -> Option<&mut Vec<KeyValue>>| {
            move |this: &mut ApiWindow,
                  table: &Entity<KvTable>,
                  _: &KvEvent,
                  _: &mut Window,
                  cx: &mut Context<ApiWindow>| {
                let rows = table.read(cx).rows(cx);
                if let Some(at) = part(this) {
                    *at = rows;
                }
                this.edited_env(cx);
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(
                &shared,
                window,
                edit(|w| Some(&mut w.wb.env_editor.as_mut()?.shared)),
            ),
            cx.subscribe_in(
                &secret,
                window,
                edit(|w| Some(&mut w.wb.env_editor.as_mut()?.secret)),
            ),
            cx.subscribe_in(
                &params,
                window,
                edit(|w| Some(&mut w.wb.env_editor.as_mut()?.scope.params)),
            ),
            cx.subscribe_in(
                &headers,
                window,
                edit(|w| Some(&mut w.wb.env_editor.as_mut()?.scope.headers)),
            ),
            cx.subscribe_in(&auth, window, |this, form, e: &AuthEvent, _, cx| {
                let auth = form.read(cx).auth.clone();
                if let (AuthEvent::Changed, Some(ed)) = (e, &mut this.wb.env_editor) {
                    ed.scope.auth = auth;
                }
                this.edited_env(cx);
            }),
            cx.subscribe_in(&scripts, window, |this, form, e: &ScriptsEvent, _, cx| {
                let (pre, tests) = form.read(cx).scripts(cx);
                match (e, &mut this.wb.env_editor) {
                    (ScriptsEvent::Changed, Some(ed)) => {
                        (ed.scope.pre_request, ed.scope.tests) = (pre, tests)
                    }
                    (ScriptsEvent::Tab, _) => this.wb.script_tab = form.read(cx).tab,
                    _ => {}
                }
                this.edited_env(cx);
            }),
            cx.subscribe_in(&settings, window, |this, form, e: &SettingsEvent, _, cx| {
                let own = form.read(cx).own.clone();
                if let (SettingsEvent::Changed, Some(ed)) = (e, &mut this.wb.env_editor) {
                    ed.scope.settings = own;
                }
                this.edited_env(cx);
            }),
        ];
        let fields = Self {
            shared,
            secret,
            params,
            headers,
            auth,
            scripts,
            settings,
            editing: None,
            cell: None,
            secrets_shown: false,
            picking: false,
            quick: Vec::new(),
            prompts: Vec::new(),
            url_completing: Default::default(),
            url_focused: false,
        };
        (fields, subscriptions)
    }
}

impl ApiWindow {
    fn edited_env(&mut self, cx: &mut Context<Self>) {
        if let Some(ed) = &mut self.wb.env_editor {
            ed.confirm_discard = false;
        }
        cx.notify();
    }

    /// Opens the editor of `env` (`None`: the globals), `add` rows for these names.
    pub(crate) fn edit_env(
        &mut self,
        env: Option<String>,
        add: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.env_ui.picking = false;
        self.env_ui.cell = self.wb.open_env_editor(env, add);
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn pick_env(
        &mut self,
        env: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.env_ui.picking = false;
        self.wb.set_env(env);
        self.sync(window, cx);
        cx.notify();
    }

    /// Fills the editor's fields when it opens, the Variables panel's when what it lists
    /// changes, and the prompt's when Send asks; tells every field the variables.
    pub(crate) fn sync_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = VarScope {
            vars: self.wb.all_vars(),
            scopes: self.wb.var_scopes(),
            window: cx.entity().downgrade(),
        };
        cx.set_global(scope);
        let editing = self.wb.env_editor.as_ref().map(|e| e.env.clone());
        let opened = editing.is_some() && editing != self.env_ui.editing;
        if editing.is_none() && self.env_ui.editing.is_some() && self.wb.dialog.is_none() {
            window.focus(&self.focus, cx);
        }
        self.env_ui.editing = editing;
        if let Some(ed) = &self.wb.env_editor {
            let (shared, secret) = (ed.shared.clone(), ed.secret.clone());
            let scope: Scope = ed.scope.clone();
            let vars = ed.vars(&self.wb.globals);
            let parent = ed.parent.clone();
            let masked = !self.env_ui.secrets_shown;
            let ui = &self.env_ui;
            for (table, rows) in [
                (&ui.shared, &shared),
                (&ui.secret, &secret),
                (&ui.params, &scope.params),
                (&ui.headers, &scope.headers),
            ] {
                let vars = Some(vars.clone());
                table.update(cx, |t, cx| {
                    t.set_rows(rows, window, cx);
                    t.set_vars(vars, cx);
                });
            }
            ui.secret
                .update(cx, |t, cx| t.set_masked(masked, window, cx));
            let inherited = parent.auth.as_ref();
            ui.auth.update(cx, |f, cx| {
                f.set(&scope.auth, "", inherited, HashMap::new(), window, cx)
            });
            let scripts = (scope.pre_request.as_str(), scope.tests.as_str());
            let tab = self.wb.script_tab;
            ui.scripts
                .update(cx, |f, cx| f.set(scripts, tab, &parent, false, window, cx));
            let every = Request {
                method: "*".into(),
                settings: scope.settings.clone(),
                inherited: parent.clone(),
                ..Default::default()
            };
            let timeout = self.wb.network.timeout_secs;
            ui.settings
                .update(cx, |f, cx| f.set(&every, timeout, window, cx));
        }
        if opened {
            match self.env_ui.cell.take() {
                Some((row, col)) => {
                    let table = self.env_ui.shared.clone();
                    table.update(cx, |t, cx| t.focus_cell(row, col, window, cx));
                }
                None => window.focus(&self.modal, cx),
            }
        }
        self.sync_quick(window, cx);
        self.sync_prompt(window, cx);
    }

    fn sync_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wb.quick_look {
            self.env_ui.quick.clear();
            return;
        }
        let shown = self.env_ui.secrets_shown;
        let scope = self.wb.in_scope();
        let env = scope
            .env
            .iter()
            .flat_map(|(name, vars)| vars.iter().map(move |v| (Some(name.clone()), v)));
        let rows: Vec<_> = env
            .chain(scope.globals.iter().map(|v| (None, v)))
            .map(|(env, v)| (env, v.name.clone(), v.value.clone(), v.secret && !shown))
            .collect();
        let same = self.env_ui.quick.len() == rows.len()
            && (self.env_ui.quick.iter().zip(&rows)).all(|((e, n, v, f), (re, rn, rv, m))| {
                (e, n, v) == (re, rn, rv) && f.read(cx).presentation().is_masked() == *m
            });
        if same {
            return;
        }
        self.env_ui.quick = rows
            .into_iter()
            .map(|(env, name, value, masked)| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(masked)
                        .default_value(value.clone())
                });
                let sub = cx.subscribe_in(&input, window, Self::quick_event);
                cx.on_release(move |_, _| drop(sub)).detach();
                (env, name, value, input)
            })
            .collect();
    }

    /// Enter or leaving the field keeps an edited value, where it lives.
    fn quick_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
            return;
        }
        let Some((env, name, value, _)) = (self.env_ui.quick.iter())
            .find(|(.., i)| i == input)
            .cloned()
        else {
            return;
        };
        let typed = input.read(cx).value().to_string();
        if typed != value {
            if let Err(e) = self.wb.set_var(env.as_deref(), &name, &typed, true) {
                self.wb.fail(e);
            }
            self.sync(window, cx);
        }
        cx.notify();
    }

    fn sync_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values = match &self.wb.dialog {
            Some(Dialog::Prompt { values, .. }) => values.clone(),
            _ => {
                if !self.env_ui.prompts.is_empty() {
                    self.env_ui.prompts.clear();
                    window.focus(&self.focus, cx);
                }
                return;
            }
        };
        if !self.env_ui.prompts.is_empty() {
            return;
        }
        self.env_ui.prompts = (values.into_iter().enumerate())
            .map(|(ix, (_, value))| {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                let sub = cx.subscribe_in(&input, window, move |this, input, e, _, cx| {
                    if let (InputEvent::Change, Some(Dialog::Prompt { values, .. })) =
                        (e, &mut this.wb.dialog)
                        && let Some((_, value)) = values.get_mut(ix)
                    {
                        *value = input.read(cx).value().to_string();
                    }
                });
                cx.on_release(move |_, _| drop(sub)).detach();
                input
            })
            .collect();
        if let Some(first) = self.env_ui.prompts.first() {
            first.update(cx, |i, cx| i.focus(window, cx));
        }
    }

    pub(crate) fn prompt_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Prompt { values, .. }) = &self.wb.dialog else {
            return None;
        };
        let rows = (values.iter().zip(&self.env_ui.prompts)).map(|((name, _), input)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_sm()
                        .child(name.trim_start_matches('?').to_owned()),
                )
                .child(div().flex_1().child(Input::new(input)))
        });
        let card = Self::card(cx)
            .child(div().font_semibold().child(t("Values for this request")))
            .children(rows)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t(
                        "Asked by {{?name}}; kept until apitool closes, never saved.",
                    )),
            )
            .child(Self::buttons(
                Button::new("prompt-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.wb.dialog = None;
                        this.sync(w, cx);
                        cx.notify();
                    })),
                [Button::new("prompt-send")
                    .primary()
                    .label(t("Send"))
                    .on_click(cx.listener(|this, _, w, cx| this.answer_prompt(w, cx)))],
            ));
        Some(card)
    }

    pub(crate) fn answer_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.answer_prompt(&self.repaint.clone());
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn delete_env_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Confirm(Doomed::Env(name))) = &self.wb.dialog else {
            return None;
        };
        let card = Self::card(cx)
            .child(div().font_semibold().child(t("Delete environment")))
            .child(crate::response::named(
                "env-delete-question",
                tf(
                    "Delete the environment \"{}\", its secret values too? This can't be undone.",
                    &[name],
                ),
            ))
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
                    .label(tf("Delete {}", &[name]))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_doomed(window, cx)))],
            ));
        Some(card)
    }

    /// What a new variable's name dialog adds: the value it stores, and on which side.
    pub(crate) fn new_var_fields(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Name {
            kind: NameKind::NewVar { value, secret, .. },
            ..
        }) = &self.wb.dialog
        else {
            return None;
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(clip(value, 120)),
                )
                .child(
                    Checkbox::new("name-secret")
                        .label(t("Secret"))
                        .tooltip(t(
                            "Kept on this machine only (in apitool.db), never written to the files. \
                     Overrides shared values; values set by scripts land here.",
                        ))
                        .checked(*secret)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            if let Some(Dialog::Name {
                                kind: NameKind::NewVar { secret, .. },
                                ..
                            }) = &mut this.wb.dialog
                            {
                                *secret = *on;
                            }
                            cx.notify();
                        })),
                )
        )
    }

    /// The active environment, picked from a list that edits any of them and makes new ones.
    /// `right`: the list opens leftwards, from the right end of the tab strip.
    pub(crate) fn env_picker(&self, right: bool, cx: &mut Context<Self>) -> Div {
        let name = (self.wb.active_env.clone()).unwrap_or_else(|| t("No environment").into());
        let color = self.wb.env_rgb().map(theme::color);
        let button = Button::new("env-picker")
            .small()
            .outline()
            .dropdown_caret(true)
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .when_some(color, |d, c| d.text_color(c).font_semibold())
                    .child(name.clone()),
            )
            .accessibility_label(name)
            .on_click(cx.listener(|this, _, _, cx| {
                this.env_ui.picking = !this.env_ui.picking;
                cx.notify();
            }));
        let list = self.env_ui.picking.then(|| {
            let active = self.wb.active_env.clone();
            let pick = |id: ElementId,
                        label: String,
                        env: Option<String>,
                        cx: &mut Context<Self>| {
                Button::new(id)
                    .ghost()
                    .small()
                    .flex_1()
                    .justify_start()
                    .label(label)
                    .selected(active == env)
                    .on_click(cx.listener(move |this, _, w, cx| this.pick_env(env.clone(), w, cx)))
            };
            let none = pick("env-none".into(), t("No environment").into(), None, cx);
            let rows: Vec<Div> = (self.wb.envs.iter().enumerate())
                .map(|(ix, env)| {
                    let label = tf("Edit {}", &[env]);
                    let edited = env.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(("env-edit", ix))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::Pencil))
                                .tooltip(label.clone())
                                .accessibility_label(label)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.edit_env(Some(edited.clone()), &[], w, cx)
                                })),
                        )
                        .child(pick(
                            ("env-pick", ix).into(),
                            env.clone(),
                            Some(env.clone()),
                            cx,
                        ))
                })
                .collect();
            deferred(
                div()
                    .id("env-list")
                    .absolute()
                    .top_full()
                    .map(|d| if right { d.right_0() } else { d.left_0() })
                    .w(px(220.))
                    .p_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().border)
                    .shadow_md()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.env_ui.picking = false;
                        cx.notify();
                    }))
                    .child(none)
                    .children(rows)
                    .child(div().h(px(1.)).bg(cx.theme().border))
                    .child(
                        Button::new("env-new")
                            .ghost()
                            .small()
                            .justify_start()
                            .icon(IconName::Plus)
                            .label(t("New environment"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.env_ui.picking = false;
                                this.wb.dialog = Some(Dialog::name(NameKind::NewEnv, ""));
                                this.sync(w, cx);
                                cx.notify();
                            })),
                    ),
            )
            .with_priority(1)
        });
        div().relative().child(button).children(list)
    }

    /// The sidebar's top: the environment, its colour, its editor, the globals and the
    /// Variables panel.
    pub(crate) fn env_bar(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let colour = self.wb.active_env.is_some().then(|| {
            let dot = self.wb.env_rgb().map_or(muted, theme::color);
            Button::new("env-colour")
                .ghost()
                .xsmall()
                .child(div().size(px(10.)).rounded_full().bg(dot))
                .tooltip(t("Colour this environment, e.g. prod in red"))
                .accessibility_label(t("Environment colour"))
                .dropdown_menu({
                    let this = cx.entity().downgrade();
                    move |mut menu, _, _| {
                        let set = |rgb| {
                            let this = this.clone();
                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                let _ = this.update(cx, |this, cx| {
                                    this.wb.set_env_color(rgb);
                                    cx.notify();
                                });
                            }
                        };
                        for (label, rgb) in ENV_COLORS {
                            let label = format!("● {}", t(label));
                            menu = menu.item(PopupMenuItem::new(label).on_click(set(Some(rgb))));
                        }
                        menu.item(PopupMenuItem::new(t("None")).on_click(set(None)))
                    }
                })
        });
        let edit = self.wb.active_env.clone().map(|env| {
            Button::new("env-edit-active")
                .ghost()
                .xsmall()
                .icon(Icon::new(Lucide::Pencil))
                .tooltip(t("Edit this environment's variables"))
                .accessibility_label(t("Edit"))
                .on_click(
                    cx.listener(move |this, _, w, cx| this.edit_env(Some(env.clone()), &[], w, cx)),
                )
        });
        let look = Button::new("quick-look")
            .ghost()
            .xsmall()
            .icon(IconName::Eye)
            .selected(self.wb.quick_look)
            .tooltip(t("Quick look: every variable in scope"))
            .accessibility_label(t("Quick look"))
            .on_click(cx.listener(|this, _, w, cx| {
                this.wb.quick_look = !this.wb.quick_look;
                this.sync(w, cx);
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .pt_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().text_color(muted).child(t("Environment")))
                    .child(
                        Button::new("env-globals")
                            .ghost()
                            .xsmall()
                            .label(t("Globals"))
                            .tooltip(t("Variables available in every environment"))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.edit_env(None, &[], w, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(self.env_picker(false, cx))
                    .children(colour)
                    .children(edit)
                    .child(look),
            )
    }

    /// The active environment's colour across the top: hard to miss when it's prod.
    pub(crate) fn env_strip(&self) -> Option<impl IntoElement> {
        let rgb = self.wb.env_rgb()?;
        let strip = div()
            .id("env-strip")
            .h(crate::chrome::ENV_STRIP)
            .flex_none()
            .bg(theme::color(rgb));
        Some(strip.test_support())
    }

    /// Names the open request uses that nothing defines, and where to define them.
    pub(crate) fn undefined_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let open = self.wb.open.as_ref()?;
        let missing = undefined(&open.draft, &self.wb.all_vars());
        if missing.is_empty() {
            return None;
        }
        let target = self
            .wb
            .active_env
            .clone()
            .unwrap_or_else(|| t("Globals").into());
        let said = tf("Undefined: {}", &[&missing.join(", ")]);
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_none()
                .pr_3()
                .child(
                    div()
                        .id("undefined")
                        .aria_label(said.clone())
                        .text_sm()
                        .text_color(theme::color(ORANGE))
                        .child(said)
                        .test_support(),
                )
                .child(
                    Button::new("define")
                        .xsmall()
                        .outline()
                        .label(tf("Define in {}…", &[&target]))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let env = this.wb.active_env.clone();
                            this.edit_env(env, &missing, w, cx)
                        })),
                ),
        )
    }

    fn secrets_eye(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new(id)
            .ghost()
            .xsmall()
            .icon(match self.env_ui.secrets_shown {
                true => IconName::EyeOff,
                false => IconName::Eye,
            })
            .selected(self.env_ui.secrets_shown)
            .tooltip(t("Show secret values"))
            .accessibility_label(t("Show secret values"))
            .on_click(cx.listener(|this, _, w, cx| {
                this.env_ui.secrets_shown = !this.env_ui.secrets_shown;
                this.sync(w, cx);
                cx.notify();
            }))
    }

    /// Every variable `{{name}}` can resolve to right now, scope by scope, docked at the
    /// right like Postman's: a value shadowed by a nearer scope is listed struck through,
    /// and environment and global values are edited in place.
    pub(crate) fn quick_look(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.wb.quick_look {
            return None;
        }
        let scope = self.wb.in_scope();
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let note = |text: String| div().text_xs().text_color(muted).child(text);
        let empty = scope.env.as_ref().is_none_or(|(_, v)| v.is_empty())
            && scope.folders.is_empty()
            && scope.globals.is_empty();
        let (env_name, env_vars) = scope.env.unzip();
        let env_vars = env_vars.unwrap_or_default();
        let above = env_vars.len();
        let typing = (self.env_ui.quick.iter())
            .position(|(.., i)| i.read(cx).focus_handle(cx).is_focused(window));
        // `first`: where these start among `env_ui.quick`, which has both scopes'.
        let field_rows = |vars: Vec<ScopeVar>, first: usize| {
            let this = cx.entity();
            let count = vars.len();
            let rows = rows_in_view(count, rems(0.5), move |i, _, cx| {
                this.update(cx, |this, cx| this.quick_row(first + i, &vars[i], cx))
                    .into_any_element()
            });
            (count > 0).then(|| rows.keep(typing.and_then(|at| at.checked_sub(first))))
        };
        let env_rows = field_rows(env_vars, 0);
        let global_rows = field_rows(scope.globals, above);
        let heading = |id: &'static str,
                       title: String,
                       tip: String,
                       env: Option<String>,
                       cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().text_sm().font_semibold().child(title))
                .child(
                    Button::new(id)
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::Pencil))
                        .tooltip(tip.clone())
                        .accessibility_label(tip)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.edit_env(env.clone(), &[], w, cx)
                        })),
                )
        };
        let folders = (!scope.folders.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child(t("Folders")))
                .child(note(t("Set in Folder settings.").into()))
                .children(scope.folders.iter().map(|(k, v)| {
                    div()
                        .flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .w(px(110.))
                                .truncate()
                                .font_family(mono.clone())
                                .child(k.clone()),
                        )
                        .child(div().truncate().child(clip(v, 60)))
                }))
        });
        let env = match &env_name {
            Some(name) => heading(
                "ql-edit-env",
                tf("Environment: {}", &[name]),
                tf("Edit {}", &[name]),
                Some(name.clone()),
                cx,
            ),
            None => div().text_sm().font_semibold().child(t("No environment")),
        };
        let globals = heading(
            "ql-edit-globals",
            t("Globals").into(),
            t("Edit Globals").into(),
            None,
            cx,
        );
        let eye = (!self.wb.secrets.is_empty()).then(|| self.secrets_eye("ql-secrets-eye", cx));
        Some(
            div()
                .id("quick-look-panel")
                .w(px(320.))
                .flex_none()
                .h_full()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .border_l_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .font_semibold()
                                .child(t("Variables in scope")),
                        )
                        .children(eye)
                        .child(
                            Button::new("ql-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip(t("Close"))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.wb.quick_look = false;
                                    this.sync(w, cx);
                                    cx.notify();
                                })),
                        ),
                )
                .child(note(
                    t("The nearest scope wins. Enter keeps an edited value, Esc puts it back.")
                        .into(),
                ))
                .children(folders)
                .child(env)
                .children(env_rows)
                .child(globals)
                .children(global_rows)
                .when(empty, |d| {
                    d.child(note(
                        t("No variables yet. Add some to an environment or to Globals.").into(),
                    ))
                })
                .child(note(tf(
                    "Always available: $guid, $timestamp, $randomInt, $randomEmail… \
                     ({} in all; type {{$ for the list)",
                    &[&DYNAMIC.len()],
                ))),
        )
    }

    /// Row `ix` of the quick look: the name, struck through under a nearer scope's, and
    /// the value's field.
    fn quick_row(&self, ix: usize, v: &ScopeVar, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let over = v.over.as_deref().map(|o| tf("Overridden by {}", &[&o]));
        let name = div()
            .id(("ql-name", ix + 1))
            .aria_label(v.name.clone())
            .w(px(110.))
            .flex_none()
            .truncate()
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone())
            .when_some(over, |d, tip| {
                d.line_through()
                    .text_color(muted)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
            })
            .child(v.name.clone())
            .test_support();
        let input = self.env_ui.quick.get(ix).map(|(.., input)| input.clone());
        let field = input.map(|input| {
            let (restored, value) = (input.clone(), v.value.clone());
            div()
                .flex_1()
                .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                    restored.update(cx, |i, cx| i.set_value(value.clone(), window, cx));
                    window.focus(&this.focus, cx);
                    cx.stop_propagation();
                }))
                .child(Input::new(&input).small())
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(name)
            .children(field)
    }

    fn dismiss_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Escape leaves the field typed in first, then closes.
        if !self.modal.is_focused(window) {
            window.focus(&self.modal, cx);
        } else {
            self.wb.close_env_editor();
            self.sync(window, cx);
        }
        cx.notify();
    }

    fn save_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.save_env_editor();
        self.sync(window, cx);
        cx.notify();
    }

    /// The environment (or globals) editor, over the window.
    pub(crate) fn env_modal(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let ed = self.wb.env_editor.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let note = |text: String| div().text_xs().text_color(muted).child(text);
        let heading = match &ed.env {
            Some(name) => tf("Environment: {}", &[name]),
            None => t("Globals").into(),
        };
        let n = (ed.shared.iter().chain(&ed.secret))
            .filter(|v| v.enabled && !v.key.is_empty())
            .count();
        let tabs = div()
            .flex()
            .gap_1()
            .children(TABS.iter().enumerate().map(|(i, tab)| {
                let tab = *tab;
                let label = match tab {
                    FolderTab::Vars if n > 0 => format!("{} ({n})", t("Variables")),
                    FolderTab::Vars => t("Variables").into(),
                    FolderTab::Params => t("Params").into(),
                    FolderTab::Headers => t("Headers").into(),
                    FolderTab::Auth => t("Auth").into(),
                    FolderTab::Settings => t("Settings").into(),
                    _ => t("Scripts").into(),
                };
                Button::new(("env-tab", i))
                    .small()
                    .label(label)
                    .selected(tab == ed.tab)
                    .toggled(tab == ed.tab)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if let Some(ed) = &mut this.wb.env_editor {
                            ed.tab = tab;
                        }
                        this.sync(w, cx);
                        cx.notify();
                    }))
            }));
        let file =
            (ed.env.as_ref()).map_or("globals.toml".into(), |n| format!("environments/{n}.toml"));
        let ui = &self.env_ui;
        let body = match ed.tab {
            FolderTab::Vars => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().font_semibold().child(t("Shared")))
                .child(note(tf(
                    "Written to {} in the workspace folder, for git.",
                    &[&file],
                )))
                .child(ui.shared.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().text_sm().font_semibold().child(t("Secret")))
                        .child(self.secrets_eye("env-secrets-eye", cx)),
                )
                .child(note(
                    t(
                        "Kept on this machine only (in apitool.db), never written to the files. \
                       Overrides shared values; values set by scripts land here.",
                    )
                    .into(),
                ))
                .child(ui.secret.clone()),
            FolderTab::Params => div().child(ui.params.clone()),
            FolderTab::Headers => div().child(ui.headers.clone()),
            FolderTab::Auth => div().child(ui.auth.clone()),
            FolderTab::Settings => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(note(
                    t(
                        "For every request below that doesn't set its own; each kind of request \
                         uses the ones that apply to it.",
                    )
                    .into(),
                ))
                .child(ui.settings.clone()),
            _ => div().h(px(320.)).child(ui.scripts.clone()),
        };
        let named = ed.env.is_some();
        let close = match ed.confirm_discard {
            true => Button::new("env-close")
                .danger()
                .label(t("Discard changes")),
            false => Button::new("env-close").label(t("Close")),
        }
        .on_click(cx.listener(|this, _, w, cx| {
            this.wb.close_env_editor();
            this.sync(w, cx);
            cx.notify();
        }));
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Button::new("env-save")
                    .primary()
                    .label(t("Save"))
                    .on_click(cx.listener(|this, _, w, cx| this.save_env(w, cx))),
            )
            .when(named, |row| {
                row.child(
                    Button::new("env-duplicate")
                        .label(t("Duplicate…"))
                        .tooltip(t(
                            "Save, then copy into a new environment (e.g. dev → prod)",
                        ))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.wb.duplicate_env();
                            this.sync(w, cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("env-postman")
                        .label(t("Copy as Postman environment"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(json) = this.wb.env_postman() {
                                cx.write_to_clipboard(ClipboardItem::new_string(json));
                            }
                            cx.notify();
                        })),
                )
            })
            .child(close)
            .child(div().flex_1())
            .when(named, |row| {
                row.child(
                    Button::new("env-delete")
                        .danger()
                        .label(t("Delete environment"))
                        .on_click(cx.listener(|this, _, w, cx| {
                            if let Some(name) =
                                this.wb.env_editor.as_ref().and_then(|e| e.env.clone())
                            {
                                this.wb.dialog = Some(Dialog::Confirm(Doomed::Env(name)));
                            }
                            this.sync(w, cx);
                            cx.notify();
                        })),
                )
            });
        let card = Self::card(cx)
            .w(px(640.))
            .max_h(relative(0.9))
            .child(div().text_lg().font_semibold().child(heading))
            .when(!named, |card| {
                card.child(note(
                    t("Available in every environment; an environment or folder variable with the same name wins.")
                        .into(),
                ))
            })
            .child(tabs)
            .child(
                div()
                    .id("env-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body)
                    .test_support(),
            )
            .when(!ed.error.is_empty(), |card| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(ed.error.clone()),
                )
            })
            .child(footer);
        Some(self.modal_overlay("env-editor", card, Self::dismiss_env, Self::save_env, cx))
    }
}
