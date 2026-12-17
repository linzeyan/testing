use std::rc::Rc;

use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, Input, InputState, Rope,
};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tree::{TreeItem, TreeState, tree};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Position, Range,
    TextEdit,
};

const VARIABLES: &[&str] = &["baseUrl", "token", "userId", "apiVersion"];

struct Variables;

impl CompletionProvider for Variables {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let text = text.to_string();
        let before = &text[..offset];
        let Some(open) = before.rfind("{{") else {
            return Task::ready(Ok(CompletionResponse::Array(vec![])));
        };
        let typed = &before[open + 2..];
        let start = position(&text, open + 2);
        let end = position(&text, offset);
        let close = if text[offset..].starts_with("}}") {
            ""
        } else {
            "}}"
        };
        let items = (VARIABLES.iter())
            .filter(|v| v.starts_with(typed))
            .map(|v| CompletionItem {
                label: (*v).into(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(start, end),
                    new_text: format!("{v}{close}"),
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.is_empty()
            && new_text
                .chars()
                .all(|c| c == '{' || c.is_ascii_alphanumeric())
    }
}

fn position(text: &str, offset: usize) -> Position {
    let before = &text[..offset];
    let line = before.matches('\n').count() as u32;
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    let character = before[start..].encode_utf16().count() as u32;
    Position::new(line, character)
}

fn workspace() -> Vec<TreeItem> {
    (0..50)
        .map(|f| {
            TreeItem::new(format!("f{f}"), format!("Folder {f}"))
                .folder(true)
                .expanded(f == 0)
                .children((0..100).map(|r| {
                    TreeItem::new(format!("f{f}/r{r}"), format!("GET /items/{r}?folder={f}"))
                }))
        })
        .collect()
}

fn big_json() -> String {
    let mut s = String::from("[\n");
    let mut i = 0;
    while s.len() < 10 * 1024 * 1024 {
        s.push_str(&format!(
            "  {{\"id\": {i}, \"name\": \"item {i}\", \"tags\": [\"a\", \"b\"], \"note\": \"中文內容 {i}\"}},\n"
        ));
        i += 1;
    }
    s.push_str("  null\n]\n");
    s
}

struct Spike {
    tree: Entity<TreeState>,
    tab: usize,
    url: Entity<InputState>,
    body: Entity<EditorState>,
    response: Entity<EditorState>,
    note: Entity<InputState>,
}

impl Spike {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx).items(workspace()));
        let url = cx.new(|cx| InputState::new(window, cx).default_value("{{baseUrl}}/items/1"));
        let body = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .default_value("{\n  \"token\": \"{{\"\n}\n");
            state.lsp_mut().completion_provider = Some(Rc::new(Variables));
            state
        });
        let response = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .default_value(big_json())
        });
        let note = cx.new(|cx| InputState::new(window, cx).placeholder("輸入中文測試 IME"));
        Self {
            tree,
            tab: 0,
            url,
            body,
            response,
            note,
        }
    }
}

impl Render for Spike {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = tree(&self.tree, |ix, entry, selected, _, _| {
            let item = entry.item();
            let mark = match (entry.is_folder(), entry.is_expanded()) {
                (true, true) => "▾ ",
                (true, false) => "▸ ",
                _ => "  ",
            };
            ListItem::new(("row", ix))
                .selected(selected)
                .pl(px(8. + 14. * entry.depth() as f32))
                .child(format!("{mark}{}", item.label))
        })
        .context_menu(|_, entry, menu, _, _| {
            let name = entry.item().label.clone();
            menu.item(PopupMenuItem::label(name))
                .separator()
                .item(PopupMenuItem::new("Rename").on_click(|_, _, _| {}))
                .item(PopupMenuItem::new("Duplicate").on_click(|_, _, _| {}))
                .item(PopupMenuItem::new("Delete").on_click(|_, _, _| {}))
        });

        let pane = match self.tab {
            0 => Editor::new(&self.body).flex_1().into_any_element(),
            1 => Editor::new(&self.response)
                .readonly(true)
                .flex_1()
                .into_any_element(),
            _ => div()
                .p_4()
                .child(Input::new(&self.note).w(px(360.)))
                .into_any_element(),
        };

        div()
            .size_full()
            .flex()
            .child(div().w(px(280.)).h_full().border_r_1().child(sidebar))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .child(Input::new(&self.url))
                    .child(
                        TabBar::new("pane")
                            .selected_index(self.tab)
                            .children([
                                Tab::new().label("Body"),
                                Tab::new().label("Response 10 MB"),
                                Tab::new().label("IME"),
                            ])
                            .on_click(cx.listener(|this, ix, _, cx| {
                                this.tab = *ix;
                                cx.notify();
                            })),
                    )
                    .child(pane),
            )
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Spike::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui_kit::base::Root;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size};

    use super::Spike;

    fn open(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Spike>) {
        cx.update(gpui_kit::init);
        let mut spike = None;
        let handle = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            let view = cx.new(|cx| Spike::new(window, cx));
            spike = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.update_window(handle.into(), |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        (handle, spike.unwrap())
    }

    fn settle(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn typing_a_variable_name_after_braces_completes_it(cx: &mut TestAppContext) {
        let (handle, spike) = open(cx);
        let body = spike.read_with(cx, |s, _| s.body.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            body.update(cx, |b, cx| b.set_value("", window, cx));
            window.click(("input", body.entity_id()), cx);
        })
        .unwrap();
        settle(handle, cx);
        for text in ["{{", "ba"] {
            cx.update_window(handle.into(), |_, window, cx| window.input(text, cx))
                .unwrap();
            settle(handle, cx);
        }
        cx.update_window(handle.into(), |_, window, cx| window.press("enter", cx))
            .unwrap();
        settle(handle, cx);
        assert_eq!(body.read_with(cx, |b, _| b.value()), "{{baseUrl}}");
    }

    #[gpui_kit::test]
    fn a_ten_megabyte_response_renders(cx: &mut TestAppContext) {
        let (handle, spike) = open(cx);
        spike.update(cx, |s, cx| {
            s.tab = 1;
            cx.notify();
        });
        let start = Instant::now();
        settle(handle, cx);
        eprintln!("10 MB response first frame: {:?}", start.elapsed());
        let len = spike.read_with(cx, |s, cx| s.response.read(cx).value().len());
        assert!(len >= 10 * 1024 * 1024);
    }

    #[gpui_kit::test]
    fn right_clicking_a_request_offers_rename(cx: &mut TestAppContext) {
        let (handle, _) = open(cx);
        settle(handle, cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.right_click(("row", 1usize), cx)
        })
        .unwrap();
        settle(handle, cx);
        cx.update_window(handle.into(), |_, window, _| {
            window.find_by_label("Rename");
        })
        .unwrap();
    }
}
