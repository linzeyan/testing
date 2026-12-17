use apitool_core::i18n::{t, tf};
use apitool_core::model::Inherited;
use apitool_core::workbench::codeedit::{
    Edit, Sel, char_of, comments, copy_lines, delete_lines, format, move_lines,
    toggle_block_comment, toggle_line_comment, unit,
};
use apitool_core::workbench::editor::source_label;
use apitool_core::workbench::forms;
use apitool_core::workbench::syntax::Lang;
use apitool_core::workbench::tabs::ScriptTab;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::window::{
    CopyLinesDown, CopyLinesUp, DeleteLines, FormatCode, MoveLinesDown, MoveLinesUp,
    ToggleBlockComment, ToggleComment,
};

pub enum ScriptsEvent {
    Changed,
    /// Pre-request or Post-response was picked.
    Tab,
    /// A test that the response keeps its shape was asked for.
    SchemaTest,
}

/// A request's, folder's or environment's Scripts tab: the pre-request script and the
/// tests, in a JavaScript editor, with snippets and what runs before them; the egui
/// edition's `scripts_editor`.
pub struct ScriptsForm {
    salt: SharedString,
    pub tab: ScriptTab,
    pub pre: Entity<EditorState>,
    pub post: Entity<EditorState>,
    /// Where the scripts that run first are set, for each tab.
    above: (Vec<String>, Vec<String>),
    /// The response shown is JSON, to seed a schema test from.
    json: bool,
    quiet: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ScriptsEvent> for ScriptsForm {}

impl ScriptsForm {
    pub fn new(salt: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut editor = |cx: &mut Context<Self>| {
            cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("javascript")
                    .line_number(true)
            })
        };
        let (pre, post) = (editor(cx), editor(cx));
        let changed = |this: &mut Self,
                       _: &Entity<EditorState>,
                       e: &InputEvent,
                       _: &mut Window,
                       cx: &mut Context<Self>| {
            if !this.quiet && matches!(e, InputEvent::Change) {
                cx.emit(ScriptsEvent::Changed);
                cx.notify();
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&pre, window, changed),
            cx.subscribe_in(&post, window, changed),
        ];
        Self {
            salt: salt.into(),
            tab: ScriptTab::Post,
            pre,
            post,
            above: Default::default(),
            json: false,
            quiet: false,
            _subscriptions: subscriptions,
        }
    }

    /// The pre-request script and the tests.
    pub fn scripts(&self, cx: &App) -> (String, String) {
        let text = |e: &Entity<EditorState>| e.read(cx).value().to_string();
        (text(&self.pre), text(&self.post))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set(
        &mut self,
        (pre, post): (&str, &str),
        tab: ScriptTab,
        inherited: &Inherited,
        json: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let labels = |list: &[(apitool_core::model::Source, String)]| {
            list.iter()
                .map(|(f, _)| source_label(f))
                .collect::<Vec<_>>()
        };
        let above = (labels(&inherited.pre_request), labels(&inherited.tests));
        let (has_pre, has_post) = self.scripts(cx);
        if (has_pre.as_str(), has_post.as_str()) == (pre, post)
            && self.tab == tab
            && self.above == above
            && self.json == json
        {
            return;
        }
        (self.tab, self.above, self.json) = (tab, above, json);
        self.quiet = true;
        for (editor, has, want) in [(&self.pre, has_pre, pre), (&self.post, has_post, post)] {
            if has != want {
                let want = want.to_owned();
                editor.update(cx, |e, cx| e.set_value(want, window, cx));
            }
        }
        self.quiet = false;
        cx.notify();
    }

    fn editor(&self) -> &Entity<EditorState> {
        match self.tab {
            ScriptTab::Pre => &self.pre,
            ScriptTab::Post => &self.post,
        }
    }

    /// `code` after the shown script's own, a blank line between.
    pub fn add(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor().clone();
        let mut text = editor.read(cx).value().to_string();
        forms::add_code(&mut text, code);
        editor.update(cx, |e, cx| e.replace_all(text, window, cx));
        cx.emit(ScriptsEvent::Changed);
        cx.notify();
    }

    /// VS Code's line keys on the script, ahead of the window's own.
    fn code_keys(&self, editor: Div, cx: &mut Context<Self>) -> Div {
        let lang = Some(Lang::JavaScript);
        editor
            .key_context("CodeEditor")
            .on_action(cx.listener(move |this, _: &ToggleComment, window, cx| {
                let prefix = comments(lang).0;
                this.code_edit(
                    |t, s| prefix.map(|p| toggle_line_comment(t, s, p)),
                    window,
                    cx,
                )
            }))
            .on_action(
                cx.listener(move |this, _: &ToggleBlockComment, window, cx| {
                    let block = comments(lang).1;
                    this.code_edit(
                        |t, s| block.map(|b| toggle_block_comment(t, s, b)),
                        window,
                        cx,
                    )
                }),
            )
            .on_action(cx.listener(|this, _: &DeleteLines, window, cx| {
                this.code_edit(|t, s| Some(delete_lines(t, s)), window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLinesUp, window, cx| {
                this.code_edit(|t, s| move_lines(t, s, true), window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLinesDown, window, cx| {
                this.code_edit(|t, s| move_lines(t, s, false), window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyLinesUp, window, cx| {
                this.code_edit(|t, s| Some(copy_lines(t, s, true)), window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyLinesDown, window, cx| {
                this.code_edit(|t, s| Some(copy_lines(t, s, false)), window, cx)
            }))
            .on_action(cx.listener(move |this, _: &FormatCode, window, cx| {
                this.code_edit(
                    |t, _| {
                        let pretty = format(t, lang, &unit(t, lang)).ok()?;
                        Some(Edit {
                            text: pretty,
                            sel: (0, 0),
                        })
                    },
                    window,
                    cx,
                )
            }))
    }

    fn code_edit(
        &mut self,
        f: impl FnOnce(&str, Sel) -> Option<Edit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.editor().clone();
        let (text, range) = {
            let e = editor.read(cx);
            (e.value().to_string(), e.selected_range())
        };
        let sel = (char_of(&text, range.start), char_of(&text, range.end));
        let Some(edit) = f(&text, sel).filter(|e| e.text != text) else {
            return;
        };
        let byte = |c: usize| {
            edit.text
                .char_indices()
                .nth(c)
                .map_or(edit.text.len(), |(b, _)| b)
        };
        let range = byte(edit.sel.0)..byte(edit.sel.1);
        editor.update(cx, |e, cx| {
            e.replace_all(edit.text.clone(), window, cx);
            e.set_selected_range(range, cx);
        });
        cx.emit(ScriptsEvent::Changed);
        cx.notify();
    }

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.salt).into()
    }

    fn tab_button(&self, tab: ScriptTab, label: &str, set: bool, cx: &mut Context<Self>) -> Button {
        let accent = cx.theme().primary;
        let id = match tab {
            ScriptTab::Pre => "pre",
            ScriptTab::Post => "post",
        };
        Button::new(self.id(id))
            .small()
            .ghost()
            .selected(self.tab == tab)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(label.to_owned())
                    .when(set, |b| {
                        b.child(div().size(px(5.)).rounded_full().bg(accent))
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tab = tab;
                cx.emit(ScriptsEvent::Tab);
                cx.notify();
            }))
    }

    fn snippets(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let snippets = match self.tab {
            ScriptTab::Pre => forms::PRE_SNIPPETS,
            ScriptTab::Post => forms::POST_SNIPPETS,
        };
        // Seeds a contract test from what came back: later sends fail when the shape
        // changes.
        let schema = self.tab == ScriptTab::Post && self.json;
        let this = cx.entity().downgrade();
        Button::new(self.id("snippets"))
            .ghost()
            .small()
            .icon(Icon::new(Lucide::Braces))
            .tooltip(t("Snippets"))
            .dropdown_menu(move |mut menu, _, _| {
                for (name, code) in snippets {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(t(name)).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.add(code, window, cx));
                    }));
                }
                if schema {
                    let this = this.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("Response matches its schema")).on_click(
                            move |_, _, cx| {
                                let _ = this.update(cx, |_, cx| cx.emit(ScriptsEvent::SchemaTest));
                            },
                        ),
                    );
                }
                menu
            })
    }
}

impl Render for ScriptsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (pre, post) = self.scripts(cx);
        let set = |s: &str| !s.trim().is_empty();
        let (template, empty, above) = match self.tab {
            ScriptTab::Pre => (t(forms::PRE_TEMPLATE), pre.is_empty(), &self.above.0),
            ScriptTab::Post => (t(forms::POST_TEMPLATE), post.is_empty(), &self.above.1),
        };
        let muted = cx.theme().muted_foreground;
        let why = t("TypeScript's types are stripped before it runs; they aren't checked.");
        let bar = div()
            .flex()
            .items_center()
            .gap_1()
            .child(self.tab_button(ScriptTab::Pre, t("Pre-request"), set(&pre), cx))
            .child(self.tab_button(ScriptTab::Post, t("Post-response"), set(&post), cx))
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(cx.theme().border))
            // Offered, not shown in the box: grey text there read as a script already set.
            .when(empty, |bar| {
                bar.child(
                    Button::new(self.id("template"))
                        .ghost()
                        .small()
                        .label(t("Insert template"))
                        .tooltip(template)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add(&format!("{template}\n"), window, cx)
                        })),
                )
            })
            .child(self.snippets(cx))
            // Nothing to pick: a script that isn't JavaScript runs as TypeScript.
            .child(
                div()
                    .id(self.id("language"))
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child("JavaScript · TypeScript")
                    .tooltip(move |window, cx| Tooltip::new(why).build(window, cx)),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(bar)
            .when(!above.is_empty(), |col| {
                let from = above.join(", ");
                col.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(tf("These run first: {}", &[&from])),
                )
            })
            .child(
                self.code_keys(
                    div()
                        .flex_1()
                        .min_h(px(160.))
                        .flex()
                        .flex_col()
                        .child(Editor::new(self.editor()).flex_1()),
                    cx,
                ),
            )
    }
}

impl crate::window::ApiWindow {
    pub(crate) fn scripts_event(
        &mut self,
        form: &Entity<ScriptsForm>,
        event: &ScriptsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ScriptsEvent::Changed => {
                let (pre, tests) = form.read(cx).scripts(cx);
                if let Some(open) = &mut self.wb.open {
                    (open.draft.pre_request, open.draft.tests) = (pre, tests);
                }
            }
            ScriptsEvent::Tab => self.wb.script_tab = form.read(cx).tab,
            ScriptsEvent::SchemaTest => {
                let body = self.wb.response.as_ref().and_then(|s| s.json_body());
                if let Some(body) = body {
                    let code = apitool_core::workbench::editor::schema_snippet(body);
                    form.update(cx, |f, cx| f.add(&code, window, cx));
                }
            }
        }
        cx.notify();
    }
}
