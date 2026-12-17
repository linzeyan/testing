use apitool_core::codegen;
use apitool_core::i18n::{t, tf};
use apitool_core::workbench::body::MAX_EDIT;
use apitool_core::workbench::syntax::{Lang, of_target};
use apitool_core::workbench::text::human_size;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Editor;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use gpui_kit::*;

use crate::window::ApiWindow;

/// The highlighter's name for a snippet's language.
fn highlighter(target: &str) -> &'static str {
    match of_target(target) {
        Some(Lang::Shell) => "bash",
        Some(Lang::Python) => "python",
        Some(Lang::JavaScript) => "javascript",
        Some(Lang::Go) => "go",
        Some(Lang::Ruby) => "ruby",
        Some(Lang::CLike) => match target.split(' ').next().unwrap_or_default() {
            "Java" => "java",
            "C#" => "csharp",
            "Kotlin" => "kotlin",
            "Swift" => "swift",
            "Rust" => "rust",
            "PHP" => "php",
            _ => "c",
        },
        _ => "text",
    }
}

impl ApiWindow {
    /// The snippet target shown: the last one picked, or its nearest for this kind.
    fn code_target(&self) -> Option<&'static str> {
        let open = self.wb.open.as_ref()?;
        Some(codegen::pick(&open.draft.method, &self.wb.code_lang))
    }

    /// The code panel's snippet, as Send would send the open request now.
    pub(crate) fn sync_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(open), Some(target), true) = (&self.wb.open, self.code_target(), self.wb.code)
        else {
            return;
        };
        let (wire, _) = open.draft.resolved(&self.wb.all_vars());
        let (text, ok) = match codegen::generate(target, wire) {
            Ok(code) if code.len() > MAX_EDIT => (
                tf(
                    "This snippet is {}: too big to show here. Copy still copies all of it.",
                    &[&human_size(code.len())],
                ),
                false,
            ),
            Ok(code) => (code, true),
            Err(e) => (e, false),
        };
        if text != self.chrome.code_shown {
            let language = if ok { highlighter(target) } else { "text" };
            self.chrome.code.update(cx, |e, cx| {
                e.set_highlighter(language, cx);
                e.set_value(text.clone(), window, cx);
            });
            (self.chrome.code_shown, self.chrome.code_ok) = (text, ok);
        }
    }

    fn copy_code(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else { return };
        let Some(target) = self.code_target() else {
            return;
        };
        let (wire, _) = open.draft.resolved(&self.wb.all_vars());
        if let Ok(code) = codegen::generate(target, wire) {
            cx.write_to_clipboard(ClipboardItem::new_string(code));
            self.wb.status = tf("Copied {} snippet", &[&target]);
            cx.notify();
        }
    }

    /// As in Postman: beside both the request and its response, so edits show live.
    pub(crate) fn code_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let open = self.wb.open.as_ref().filter(|_| self.wb.code)?;
        let target = self.code_target()?;
        let targets = codegen::targets(&open.draft.method);
        let this = cx.entity().downgrade();
        let picker = Button::new("code-lang")
            .ghost()
            .small()
            .dropdown_caret(true)
            .label(target)
            .dropdown_menu(move |mut menu, _, _| {
                for name in targets.clone() {
                    let this = this.clone();
                    let item = PopupMenuItem::new(name).checked(name == target).on_click(
                        move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                if this.wb.code_lang != name {
                                    this.wb.code_lang = name.to_owned();
                                    this.wb.save_state();
                                }
                                cx.notify();
                            });
                        },
                    );
                    menu = menu.item(item);
                }
                menu
            });
        let panel = div()
            .id("code-panel")
            .w(px(380.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(picker)
                    .child(div().flex_1())
                    .child(
                        Button::new("code-copy")
                            .primary()
                            .small()
                            .label(t("Copy"))
                            .disabled(!self.chrome.code_ok)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_code(cx))),
                    )
                    .child(
                        Button::new("code-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(t("Close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wb.code = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("Variables are filled in; scripts don't run.")),
            )
            .child(
                Editor::new(&self.chrome.code)
                    .readonly(true)
                    .flex_1()
                    .min_h_0(),
            );
        Some(panel)
    }
}
