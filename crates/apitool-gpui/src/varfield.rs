use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use apitool_core::i18n::{t, tf};
use apitool_core::model::resolve;
use apitool_core::workbench::palette::{GREEN, RED};
use apitool_core::workbench::vars::{
    clip, completion_context, decode_component, encode_component, insert, var_spans,
    var_suggestions,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Editor, EditorState, Enter, Escape, InputState, MoveDown, MoveUp,
};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::window::ApiWindow;

/// What `{{…}}` resolves to and where a selection can be stored, for every field the
/// window draws; set by the window as they change.
pub struct VarScope {
    pub vars: HashMap<String, String>,
    pub scopes: Vec<(Option<String>, Vec<String>)>,
    pub window: WeakEntity<ApiWindow>,
}

impl Global for VarScope {}

/// The `{{` list of an owner's fields: which field and text it was worked out for, the
/// entry picked with the arrows, and whether Escape put it away.
#[derive(Clone, Default)]
pub struct Completing(Rc<RefCell<Popup>>);

#[derive(Default)]
struct Popup {
    at: Option<(EntityId, SharedString, usize)>,
    selected: usize,
    dismissed: bool,
    offer: Option<Offer>,
}

#[derive(Clone)]
struct Offer {
    field: EntityId,
    open: usize,
    end: usize,
    names: Vec<String>,
}

#[cfg(test)]
thread_local! {
    /// Each field's `{{…}}` as last painted, and whether it was known.
    pub static PAINTED: RefCell<HashMap<EntityId, Vec<(String, bool)>>> = Default::default();
}

/// The window's variables, or none before it set them.
pub fn all_vars(cx: &App) -> HashMap<String, String> {
    (cx.try_global::<VarScope>()).map_or_else(HashMap::new, |s| s.vars.clone())
}

impl Completing {
    /// Works out the list for `field` as it is now: the entry selected starts at the
    /// variable already there, and moves only with the arrows.
    fn refresh(&self, field: &Entity<InputState>, vars: &HashMap<String, String>, cx: &App) {
        let state = field.read(cx);
        let text = state.value();
        let cursor = state.cursor().min(text.len());
        let key = (field.entity_id(), text.clone(), cursor);
        let mut popup = self.0.borrow_mut();
        let found = (state.selected_range().is_empty() && !state.presentation().is_masked())
            .then(|| {
                let chars = text[..cursor].chars().count();
                let (open, _, end, prefix) = completion_context(&text, chars)?;
                let (list, current) = var_suggestions(&text, (open, end, &prefix), vars);
                let names: Vec<String> = list.into_iter().map(|(n, _)| n).collect();
                (!names.is_empty()).then_some((open, end, names, current))
            })
            .flatten();
        if popup.at.as_ref() != Some(&key) {
            popup.selected = found.as_ref().and_then(|f| f.3).unwrap_or(0);
            popup.dismissed = false;
            popup.at = Some(key);
        }
        popup.offer = found.map(|(open, end, names, _)| Offer {
            field: field.entity_id(),
            open,
            end,
            names,
        });
    }

    fn shown(&self, field: EntityId) -> Option<(Offer, usize)> {
        let popup = self.0.borrow();
        let offer = popup.offer.clone().filter(|o| o.field == field)?;
        (!popup.dismissed).then_some((offer, popup.selected))
    }

    fn step(&self, field: EntityId, by: isize) -> bool {
        let Some((offer, at)) = self.shown(field) else {
            return false;
        };
        let last = offer.names.len() as isize - 1;
        self.0.borrow_mut().selected = (at as isize + by).clamp(0, last) as usize;
        true
    }
}

fn pick(field: &Entity<InputState>, offer: &Offer, name: &str, window: &mut Window, cx: &mut App) {
    field.update(cx, |s, cx| {
        let mut text = s.value().to_string();
        let at = insert(&mut text, offer.open, offer.end, name);
        let byte = text.char_indices().nth(at).map_or(text.len(), |(i, _)| i);
        s.replace_all(text, window, cx);
        s.set_selected_range(byte..byte, cx);
    });
}

/// A text field that knows `{{variables}}`: each is marked green when defined and red when
/// not, hovering shows the text they make, `{{` lists the names to pick with the arrows
/// and Enter, and a right-click offers to encode, decode or store the selection.
pub fn var_field(
    field: &Entity<InputState>,
    input: impl IntoElement,
    vars: &HashMap<String, String>,
    completing: &Completing,
    focused: bool,
    cx: &App,
) -> impl IntoElement {
    let state = field.read(cx);
    let text = state.value().to_string();
    let masked = state.presentation().is_masked();
    let spans: Vec<(Range<usize>, bool)> = match masked {
        true => Vec::new(),
        false => var_spans(&text, vars),
    };
    if focused {
        completing.refresh(field, vars, cx);
    }
    let shown = completing.shown(field.entity_id()).filter(|_| focused);
    let tip = (!spans.is_empty()).then(|| {
        let mut missing = Vec::new();
        let resolved = resolve(&text, vars, &mut missing);
        let mut tip = clip(&resolved, 400);
        if !missing.is_empty() {
            tip = format!("{tip}\n{}", tf("Undefined: {}", &[&missing.join(", ")]));
        }
        tip
    });
    let list = shown.map(|(offer, selected)| {
        let items = offer.names.iter().enumerate().map(|(ix, name)| {
            let (field, offer, name) = (field.clone(), offer.clone(), name.clone());
            Button::new(("var-pick", ix))
                .ghost()
                .xsmall()
                .label(name.clone())
                .selected(ix == selected)
                .on_click(move |_, window, cx| pick(&field, &offer, &name, window, cx))
        });
        deferred(
            div()
                .absolute()
                .top_full()
                .left_0()
                .min_w(px(180.))
                .max_h(px(240.))
                .p_1()
                .flex()
                .flex_col()
                .rounded(cx.theme().radius)
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_md()
                .children(items),
        )
        .with_priority(1)
    });
    let marks = {
        let field = field.clone();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let state = field.read(cx);
                #[cfg(test)]
                PAINTED.with(|p| {
                    let text = state.value();
                    let spans = spans.iter().map(|(r, k)| (text[r.clone()].to_owned(), *k));
                    p.borrow_mut().insert(field.entity_id(), spans.collect());
                });
                for (range, known) in &spans {
                    let Some(b) = state.range_to_bounds(range) else {
                        continue;
                    };
                    let color = theme::color(if *known { GREEN } else { RED });
                    window.paint_quad(fill(b, color.opacity(0.15)));
                    let line = Bounds::new(
                        point(b.left(), b.bottom() - px(1.5)),
                        size(b.size.width, px(1.5)),
                    );
                    window.paint_quad(fill(line, color));
                }
            },
        )
        .absolute()
        .inset_0()
    };
    let (up, down, enter, escape) = (
        completing.clone(),
        completing.clone(),
        completing.clone(),
        completing.clone(),
    );
    let id = field.entity_id();
    let picked = field.clone();
    let inner = div()
        .id(id_of(id))
        .relative()
        .w_full()
        .capture_action(move |_: &MoveUp, window, cx| {
            if up.step(id, -1) {
                window.refresh();
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &MoveDown, window, cx| {
            if down.step(id, 1) {
                window.refresh();
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &Enter, window, cx| {
            if let Some((offer, at)) = enter.shown(id) {
                pick(&picked, &offer, &offer.names[at], window, cx);
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &Escape, window, cx| {
            if escape.shown(id).is_some() {
                escape.0.borrow_mut().dismissed = true;
                window.refresh();
                cx.stop_propagation();
            }
        })
        .child(input)
        .child(marks)
        .children(list)
        .when_some(tip, |div, tip| {
            div.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        });
    div()
        .id(("var-menu", id.as_u64() as usize))
        .flex_1()
        .context_menu({
            let field = field.clone();
            move |menu, window, cx| selection_menu(menu, &field, window, cx)
        })
        .child(inner.test_support())
}

fn id_of(field: EntityId) -> ElementId {
    ("var-field", field.as_u64() as usize).into()
}

/// Status and stores go through the window, which owns them.
fn to_window(cx: &mut App, window: &mut Window, f: impl FnOnce(&mut ApiWindow)) {
    let Some(this) = cx.try_global::<VarScope>().map(|s| s.window.clone()) else {
        return;
    };
    let _ = this.update(cx, |this, cx| {
        f(this);
        this.sync(window, cx);
        cx.notify();
    });
}

/// A field's right-click menu: the usual edits, encoding the selection in place, and
/// storing it as a variable.
fn selection_menu(
    menu: PopupMenu,
    field: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let state = field.read(cx);
    let range = state.selected_range();
    let text = state.value().to_string();
    let selected = (!range.is_empty()).then(|| text[range.clone()].to_owned());
    let has = selected.is_some();
    let edit =
        |label: &'static str,
         f: fn(&mut InputState, &str, &mut Window, &mut Context<InputState>)| {
            let field = field.clone();
            PopupMenuItem::new(t(label)).on_click(move |_, window, cx| {
                field.update(cx, |s, cx| {
                    let selected = s.selected_value().to_string();
                    f(s, &selected, window, cx)
                })
            })
        };
    let replace = |label: &'static str, change: fn(&str) -> Option<String>| {
        let field = field.clone();
        PopupMenuItem::new(t(label))
            .disabled(!has)
            .on_click(move |_, window, cx| {
                let (start, selected) = {
                    let s = field.read(cx);
                    (s.selected_range().start, s.selected_value().to_string())
                };
                let Some(new) = change(&selected) else {
                    let why = t("Not decoded: the selection isn't valid URI encoding");
                    return to_window(cx, window, |w| w.wb.status = why.into());
                };
                field.update(cx, |s, cx| {
                    s.replace(new.clone(), window, cx);
                    // Selected still, so a decode can be undone by an encode.
                    s.set_selected_range(start..start + new.len(), cx);
                });
            })
    };
    let menu = menu
        .item(
            edit("Cut", |s, sel, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(sel.to_owned()));
                s.replace("", window, cx);
            })
            .disabled(!has),
        )
        .item(
            edit("Copy", |_, sel, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(sel.to_owned()))
            })
            .disabled(!has),
        )
        .item(edit("Paste", |s, _, window, cx| {
            let pasted = cx.read_from_clipboard().and_then(|c| c.text());
            if let Some(pasted) = pasted {
                s.replace(pasted, window, cx);
            }
        }))
        .item(edit("Select all", |s, _, window, cx| {
            s.select_all(window, cx)
        }))
        .separator()
        .item(replace("Encode URI component", |s| {
            Some(encode_component(s))
        }))
        .item(replace("Decode URI component", decode_component));
    set_as_variable(menu, selected, window, cx)
}

/// "Set as variable in …" for each scope the window offers, storing `selected` as it is.
pub fn set_as_variable(
    mut menu: PopupMenu,
    selected: Option<String>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let scopes = (cx.try_global::<VarScope>()).map_or_else(Vec::new, |s| s.scopes.clone());
    let Some(value) = selected.filter(|_| !scopes.is_empty()) else {
        return menu;
    };
    menu = menu.separator();
    for (env, names) in scopes {
        let scope = env.clone().unwrap_or_else(|| t("Globals").into());
        let value = value.clone();
        menu = menu.submenu(
            tf("Set as variable in {}", &[&scope]),
            window,
            cx,
            move |mut menu, _, _| {
                let set = |name: Option<String>| {
                    let (env, value) = (env.clone(), value.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let (env, name, value) = (env.clone(), name.clone(), value.clone());
                        to_window(cx, window, |w| w.wb.set_picked(env, name, value));
                    }
                };
                for name in &names {
                    let item = PopupMenuItem::new(name.clone()).on_click(set(Some(name.clone())));
                    menu = menu.item(item);
                }
                if !names.is_empty() {
                    menu = menu.separator();
                }
                menu.item(PopupMenuItem::new(t("New variable…")).on_click(set(None)))
            },
        );
    }
    menu
}

/// The response body, whose right-click menu copies the selection or stores it as a
/// variable; the body itself stays as the server sent it.
pub fn response_body(body: &Entity<EditorState>) -> AnyElement {
    let menu_body = body.clone();
    let editor = Editor::new(body).readonly(true).bordered(false).size_full();
    div()
        .id("resp-body-menu")
        .size_full()
        .child(
            div()
                .id("resp-body")
                .size_full()
                .child(editor)
                .test_support(),
        )
        .context_menu(move |menu, window, cx| {
            let selected = menu_body.read(cx).selected_value().to_string();
            if selected.is_empty() {
                let hint =
                    PopupMenuItem::new(t("Select text to set it as a variable")).disabled(true);
                return menu.item(hint);
            }
            let copied = selected.clone();
            let menu = menu
                .item(PopupMenuItem::new(clip(&selected, 40)).disabled(true))
                .item(PopupMenuItem::new(t("Copy")).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                }));
            set_as_variable(menu, Some(selected), window, cx)
        })
        .into_any_element()
}
