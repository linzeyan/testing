use apitool_core::i18n::t;
use apitool_core::model::Example;
use apitool_core::workbench::forms;
use apitool_core::workbench::palette::status_rgb;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

pub enum DocsEvent {
    Changed,
}

/// A request's Docs tab: Markdown written, or previewed; the egui edition's
/// `docs_editor`.
pub struct DocsForm {
    salt: SharedString,
    pub text: Entity<TextareaState>,
    /// One for every Docs tab, so reading through requests' docs stays reading.
    pub preview: bool,
    quiet: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DocsEvent> for DocsForm {}

impl DocsForm {
    pub fn new(salt: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| TextareaState::new(window, cx));
        let sub = cx.subscribe_in(&text, window, |this, _, e, _, cx| {
            if !this.quiet && matches!(e, InputEvent::Change) {
                cx.emit(DocsEvent::Changed);
                cx.notify();
            }
        });
        Self {
            salt: salt.into(),
            text,
            preview: false,
            quiet: false,
            _subscriptions: vec![sub],
        }
    }

    pub fn value(&self, cx: &App) -> String {
        self.text.read(cx).value().to_string()
    }

    pub fn set(&mut self, description: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.value(cx) == description {
            return;
        }
        self.quiet = true;
        let text = description.to_owned();
        self.text.update(cx, |t, cx| t.set_value(text, window, cx));
        self.quiet = false;
        cx.notify();
    }

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.salt).into()
    }
}

impl Render for DocsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.value(cx);
        let muted = cx.theme().muted_foreground;
        let mode = |this: &Self, id: &str, label: &str, preview: bool, cx: &mut Context<Self>| {
            Button::new(this.id(id))
                .small()
                .ghost()
                .selected(this.preview == preview)
                .label(label.to_owned())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.preview = preview;
                    cx.notify();
                }))
        };
        let template = t(forms::DOCS_TEMPLATE);
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(mode(self, "write", t("Write"), false, cx))
            .child(mode(self, "preview", t("Preview"), true, cx))
            .child(div().text_sm().text_color(muted).child(t(
                "Markdown. A folder's right-click menu exports these docs as Markdown or OpenAPI.",
            )))
            // Offered, not shown in the box: grey text there read as docs already written.
            .when(text.is_empty(), |bar| {
                bar.child(
                    Button::new(self.id("template"))
                        .small()
                        .outline()
                        .label(t("Insert template"))
                        .tooltip(template)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let mut text = this.value(cx);
                            text.push_str(template);
                            this.text
                                .update(cx, |t, cx| t.replace_all(text, window, cx));
                            cx.emit(DocsEvent::Changed);
                            cx.notify();
                        })),
                )
            });
        let body = match self.preview {
            true => div()
                .flex()
                .flex_col()
                .gap_2()
                .when(text.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .test_text(t("Nothing written yet."))
                            .child(t("Nothing written yet.")),
                    )
                })
                .child(
                    TextView::markdown(self.id("markdown"), text)
                        .selectable(true)
                        .on_link_click(|url, event, _, cx| {
                            if !event.is_right_click() && apitool_core::auth::link_opens(url) {
                                cx.open_url(url);
                            }
                        }),
                )
                .into_any_element(),
            false => Textarea::new(&self.text)
                .flex_1()
                .min_h(px(160.))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(bar)
            .child(body)
    }
}

pub enum ExamplesEvent {
    Changed,
}

struct Shown {
    name: Entity<InputState>,
    status: Entity<InputState>,
    body: Entity<EditorState>,
    open: bool,
    _subscriptions: Vec<Subscription>,
}

/// A request's saved examples, each folded under its status and name; the egui
/// edition's `examples_editor`.
pub struct ExamplesForm {
    pub examples: Vec<Example>,
    shown: Vec<Shown>,
    quiet: bool,
}

impl EventEmitter<ExamplesEvent> for ExamplesForm {}

impl ExamplesForm {
    pub fn new() -> Self {
        Self {
            examples: Vec::new(),
            shown: Vec::new(),
            quiet: false,
        }
    }

    pub fn set(&mut self, examples: &[Example], window: &mut Window, cx: &mut Context<Self>) {
        if self.examples == examples {
            return;
        }
        self.examples = examples.to_vec();
        self.quiet = true;
        self.shown.truncate(examples.len());
        while self.shown.len() < examples.len() {
            let row = Self::row(window, cx);
            self.shown.push(row);
        }
        for (shown, ex) in self.shown.iter().zip(examples) {
            let status = ex.status.to_string();
            if shown.name.read(cx).value().as_ref() != ex.name {
                let name = ex.name.clone();
                shown.name.update(cx, |i, cx| i.set_value(name, window, cx));
            }
            if shown.status.read(cx).value().trim().parse::<u16>().ok() != Some(ex.status) {
                shown
                    .status
                    .update(cx, |i, cx| i.set_value(status, window, cx));
            }
            if shown.body.read(cx).value().as_ref() != ex.body {
                let body = ex.body.clone();
                shown.body.update(cx, |b, cx| b.set_value(body, window, cx));
            }
        }
        self.quiet = false;
        cx.notify();
    }

    fn row(window: &mut Window, cx: &mut Context<Self>) -> Shown {
        let name = cx.new(|cx| InputState::new(window, cx));
        let status = cx.new(|cx| InputState::new(window, cx));
        let body = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, |this, input, e, _, cx| {
                if matches!(e, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    let id = input.entity_id();
                    this.edit(|s| s.name.entity_id() == id, |ex| ex.name = text, cx);
                }
            }),
            cx.subscribe_in(&status, window, |this, input, e, _, cx| {
                let typed = input.read(cx).value().trim().parse::<u16>().ok();
                let typed = typed.filter(|n| (100..=599).contains(n));
                if let (InputEvent::Change, Some(n)) = (e, typed) {
                    let id = input.entity_id();
                    this.edit(|s| s.status.entity_id() == id, |ex| ex.status = n, cx);
                }
            }),
            cx.subscribe_in(&body, window, |this, input, e, _, cx| {
                if matches!(e, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    let id = input.entity_id();
                    this.edit(|s| s.body.entity_id() == id, |ex| ex.body = text, cx);
                }
            }),
        ];
        Shown {
            name,
            status,
            body,
            open: false,
            _subscriptions: subscriptions,
        }
    }

    fn edit(
        &mut self,
        which: impl Fn(&Shown) -> bool,
        f: impl FnOnce(&mut Example),
        cx: &mut Context<Self>,
    ) {
        if self.quiet {
            return;
        }
        let Some(ix) = self.shown.iter().position(which) else {
            return;
        };
        if let Some(ex) = self.examples.get_mut(ix) {
            f(ex);
            cx.emit(ExamplesEvent::Changed);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn fields(&self, ix: usize) -> (EntityId, EntityId) {
        (
            self.shown[ix].name.entity_id(),
            self.shown[ix].status.entity_id(),
        )
    }
}

impl Render for ExamplesForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = (self.examples.iter().zip(&self.shown).enumerate()).map(|(ix, (ex, shown))| {
            let header = div()
                .id(("example", ix))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::color(status_rgb(ex.status)))
                .child(
                    gpui_kit::component::Icon::new(match shown.open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    })
                    .xsmall(),
                )
                .child(forms::example_title(ex))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(shown) = this.shown.get_mut(ix) {
                        shown.open = !shown.open;
                        cx.notify();
                    }
                }))
                .test_support();
            let body = div()
                .flex()
                .flex_col()
                .gap_2()
                .pl_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .child(t("Name"))
                        .child(div().w(px(240.)).child(Input::new(&shown.name).small()))
                        .child(t("Status"))
                        .child(div().w(px(72.)).child(Input::new(&shown.status).small()))
                        .child(
                            Button::new(("example-delete", ix))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Delete)
                                .tooltip(t("Delete example"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if ix < this.examples.len() {
                                        this.examples.remove(ix);
                                        this.shown.remove(ix);
                                        cx.emit(ExamplesEvent::Changed);
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .child(Editor::new(&shown.body).h(px(200.)));
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .when(shown.open, |col| col.child(body))
        });
        div().flex().flex_col().gap_2().children(items)
    }
}

impl crate::window::ApiWindow {
    pub(crate) fn docs_event(
        &mut self,
        form: &Entity<DocsForm>,
        _: &DocsEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = form.read(cx).value(cx);
        if let Some(open) = &mut self.wb.open {
            open.draft.description = text;
        }
        cx.notify();
    }

    pub(crate) fn examples_event(
        &mut self,
        form: &Entity<ExamplesForm>,
        _: &ExamplesEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let examples = form.read(cx).examples.clone();
        if let Some(open) = &mut self.wb.open {
            open.draft.examples = examples;
        }
        cx.notify();
    }
}
