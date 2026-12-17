//! Text fields that understand `{{variables}}`: defined names are green, undefined red,
//! hovering shows the resolved text, and typing `{{` opens an autocomplete list
//! (↑/↓ to pick, Enter or click to insert, Esc to dismiss). Right-click edits the
//! selection or stores it as a variable.

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob};
use eframe::egui::{self, Color32, FontId, Id, Key, Modifiers, PointerButton, RichText, TextStyle};

use crate::app::{menu_item, menu_title};
use crate::i18n::{t, tf};
use crate::icons as icon;
use crate::model;
use crate::syntax;
use crate::workbench::syntax::Lang;
use crate::workbench::vars::{
    MAX_SUGGESTIONS, clip, completion_context, decode_component, encode_component, insert,
    suggest_words, var_spans, var_suggestions,
};

// As app.rs GREEN: readable on both themes.
pub const DEFINED: Color32 = Color32::from_rgb(40, 150, 70);
pub const UNDEFINED: Color32 = Color32::from_rgb(220, 80, 80);

/// What completes besides `{{variables}}`.
pub enum Complete<'a> {
    None,
    /// The whole field, from these words with their descriptions (header names).
    Words(&'a [(&'a str, &'static str)]),
    /// The word at the cursor: given the text and the cursor's byte offset, where that
    /// word starts and what can go there, with a description each (GraphQL fields).
    At(&'a CompleteAt<'a>),
}

pub type CompleteAt<'a> = dyn Fn(&str, usize) -> Option<(usize, Vec<(String, String)>)> + 'a;

/// Where the right-click menu can store a selection: the active environment, if any, then
/// the globals (`None`), each with its variable names.
pub type Scopes = Vec<(Option<String>, Vec<String>)>;

/// What the right-click menu leaves for the window, which owns the environments and the
/// status bar.
#[derive(Clone)]
pub enum Picked {
    /// Store `value` as `name` in `env` (`None`: the globals); without a name, ask for one.
    Set {
        env: Option<String>,
        name: Option<String>,
        value: String,
    },
    Status(String),
}

const SCOPES: &str = "var-scopes";
const PICKED: &str = "var-picked";

/// Set each frame before the fields are drawn: their menus can't see the window's state.
pub fn offer(ctx: &egui::Context, scopes: Scopes) {
    ctx.data_mut(|d| d.insert_temp(Id::new(SCOPES), scopes));
}

pub fn picked(ctx: &egui::Context) -> Option<Picked> {
    // In an Option: `remove_temp` wants a Default.
    ctx.data_mut(|d| d.remove_temp::<Option<Picked>>(Id::new(PICKED)))
        .flatten()
}

#[derive(Clone, Copy, Default)]
struct Popup {
    /// Byte offset of the `{{` or word being completed.
    start: usize,
    selected: usize,
    visible: bool,
    dismissed: bool,
}

/// Text past this gets no editor: egui lays out every character at about 300 bytes each
/// (a 10 MB body took 3.6 GB), which a machine with under 1 GB free can't hold.
pub const MAX_EDIT: usize = 128 * 1024;

/// For text too big to edit: a note with its start and a Clear button, in place of the
/// editor. A paste that would make it too big is taken here, before the editor lays it
/// out. `None` when the text can be edited as usual.
pub fn too_big(ui: &mut egui::Ui, id: Id, text: &mut String) -> Option<egui::Response> {
    let mut pasted = false;
    if ui.memory(|m| m.has_focus(id)) {
        let paste = ui.input_mut(|i| {
            let big = |e: &egui::Event| matches!(e, egui::Event::Paste(s) if text.len() + s.len() > MAX_EDIT);
            let at = i.events.iter().position(big)?;
            match i.events.remove(at) {
                egui::Event::Paste(s) => Some(s),
                _ => None,
            }
        });
        if let Some(s) = paste {
            let chars = egui::TextEdit::load_state(ui.ctx(), id)
                .and_then(|s| s.cursor.char_range())
                .map(|r| r.as_sorted_char_range());
            let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(b, _)| b);
            let range = chars.map_or(text.len()..text.len(), |r| byte(r.start.0)..byte(r.end.0));
            text.replace_range(range, &s);
            pasted = true;
        }
    }
    if text.len() <= MAX_EDIT {
        return None;
    }
    let size = match text.len() {
        n if n < 1 << 20 => format!("{} KB", n >> 10),
        n => format!("{:.1} MB", n as f64 / 1_048_576.0),
    };
    let start: String = text.chars().take(300).collect();
    let mut response = ui
        .group(|ui| {
            ui.label(format!(
                "{size}: too big to edit here, laying it out would take more memory than \
                 this machine may have. It's kept and sent as it is."
            ));
            ui.label(
                RichText::new(format!("{}…", start.trim_end()))
                    .monospace()
                    .weak(),
            );
            crate::app::icon_button(ui, icon::ERASER, t("Clear"), None).on_hover_text(t("Clear"))
        })
        .inner;
    if response.clicked() {
        text.clear();
        response.mark_changed();
    }
    if pasted {
        response.mark_changed();
    }
    Some(response)
}

/// `configure` adds hint text, width, rows… to the TextEdit; `id` must be stable across
/// frames because the autocomplete state is keyed by it. `complete` says what completes
/// outside `{{`. `lang` colours the text as code under the `{{var}}`s.
// A builder for one function would be more code than the long argument list.
#[allow(clippy::too_many_arguments)]
pub fn var_edit(
    ui: &mut egui::Ui,
    id: Id,
    text: &mut String,
    vars: &HashMap<String, String>,
    style: TextStyle,
    multiline: bool,
    lang: Option<Lang>,
    complete: Complete<'_>,
    configure: impl FnOnce(egui::TextEdit<'_>) -> egui::TextEdit<'_>,
) -> egui::Response {
    if let Some(response) = too_big(ui, id, text) {
        return response;
    }
    let popup_id = id.with("vars-popup");
    let focused_before = ui.memory(|m| m.has_focus(id));
    let mut popup: Popup = ui.data(|d| d.get_temp(popup_id)).unwrap_or_default();
    // Keys must be taken before the TextEdit sees them, or Enter would end editing.
    let mut accept = false;
    let mut moved = false;
    if focused_before && popup.visible {
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                popup.selected += 1;
                moved = true;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                popup.selected = popup.selected.saturating_sub(1);
                moved = true;
            }
            accept = i.consume_key(Modifiers::NONE, Key::Enter);
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                popup.dismissed = true;
            }
        });
    }

    // A multi-line field is code (a body, a query, a key): VS Code's keys, find and replace.
    // After the popup took its keys, so Enter still picks a suggestion.
    let typed = multiline && crate::codeedit::before(ui, id, text, lang);

    let font = style.resolve(ui.style());
    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
        let text = buf.as_str();
        let spans = var_spans(text, vars);
        let marks = (multiline)
            .then(|| crate::codeedit::found(ui.ctx(), id, text))
            .flatten();
        let looks = syntax::looks(ui.visuals());
        let key = (
            text,
            &spans,
            &marks,
            &font,
            lang,
            wrap_width.to_bits(),
            looks,
        );
        syntax::cached(ui, key, || {
            let mut job = highlight(text, &spans, &font, lang, ui.visuals());
            if let Some(marks) = &marks {
                crate::codeedit::mark(&mut job, ui, marks);
            }
            job.wrap.max_width = wrap_width;
            job
        })
    };
    let right_click = ui.input(|i| i.pointer.button_pressed(PointerButton::Secondary));
    let selected = right_click
        .then(|| {
            egui::TextEdit::load_state(ui.ctx(), id)?
                .cursor
                .char_range()
        })
        .flatten()
        .filter(|r| !r.is_empty());
    let edit = if multiline {
        egui::TextEdit::multiline(text)
    } else {
        egui::TextEdit::singleline(text)
    };
    let output = configure(edit.id(id).layouter(&mut layouter)).show(ui);
    let replaced = multiline && crate::codeedit::after(ui, id, text, &output);
    let mut response = output.response.response.clone();
    if typed || replaced {
        response.mark_changed();
    }
    let focused = focused_before || response.has_focus();

    // egui moves the cursor to a right-click as to a left one, dropping the selection the
    // menu is for. It's put back, and kept for the menu: a click on a menu item takes focus
    // from the field, and egui collapses an unfocused field's selection.
    let kept = id.with("menu-selection");
    if right_click && response.hovered() {
        if let Some(range) = selected {
            let mut state = output.state.clone();
            state.cursor.set_char_range(Some(range));
            state.store(ui.ctx(), id);
        }
        let chars = selected
            .map(|r| r.as_sorted_char_range())
            .map(|r| [r.start.0, r.end.0]);
        ui.data_mut(|d| d.insert_temp(kept, chars));
    }

    let cursor = output
        .cursor_range
        .filter(|r| r.is_empty())
        .map(|r| r.primary.index.0);
    let context = cursor
        .filter(|_| focused)
        .and_then(|c| completion_context(text, c));
    // Outside a `{{`: the word at the cursor, as (its start, the cursor, what can go there).
    let word = match (&context, &complete, cursor) {
        (None, Complete::At(at), Some(c)) if focused => {
            let byte = text.char_indices().nth(c).map_or(text.len(), |(i, _)| i);
            at(text, byte).map(|(start, mut list)| {
                list.truncate(MAX_SUGGESTIONS);
                (start, byte, list)
            })
        }
        _ => None,
    };
    // Else the field as a whole completes from `words`.
    let start = match (&context, &word, &complete) {
        (Some((start, ..)), ..) | (None, Some((start, ..)), _) => Some(*start),
        (None, None, Complete::Words(w)) if focused && cursor.is_some() && !w.is_empty() => {
            Some(usize::MAX)
        }
        _ => None,
    };
    let mut suggestions = Vec::new();
    // A list just opening starts on the variable already there, scrolled to it.
    let mut opening = false;
    if let Some(start) = start {
        if popup.start != start {
            popup = Popup {
                start,
                ..Default::default()
            };
        }
        if !popup.dismissed {
            let mut current = None;
            suggestions = match (&context, &word, &complete) {
                (Some((open, _, end, prefix)), ..) => {
                    let list;
                    (list, current) = var_suggestions(text, (*open, *end, prefix), vars);
                    list
                }
                (None, Some((_, _, list)), _) => list.clone(),
                (None, None, Complete::Words(w)) => suggest_words(text, w),
                _ => Vec::new(),
            };
            opening = !popup.visible;
            if let Some(i) = current.filter(|_| opening) {
                popup.selected = i;
            }
        }
    }
    let showing = !suggestions.is_empty();
    popup.selected = popup.selected.min(suggestions.len().saturating_sub(1));

    // A word mid-text gets its list under the cursor; a whole field under the field.
    let below = match (&word, &output.cursor_range) {
        (Some(_), Some(r)) => {
            let at = output.galley.pos_from_cursor(r.primary);
            output.galley_pos + at.left_bottom().to_vec2()
        }
        _ => response.rect.left_bottom(),
    };
    if showing {
        egui::Area::new(popup_id)
            .order(egui::Order::Foreground)
            .fixed_pos(below)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(240.0);
                    // Every variable, when picking another one, can be more than fit.
                    let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                    egui::ScrollArea::vertical()
                        .max_height(row * MAX_SUGGESTIONS as f32)
                        .show(ui, |ui| {
                            for (i, (name, value)) in suggestions.iter().enumerate() {
                                let item = ui.horizontal(|ui| {
                                    let r = crate::app::selectable_label(
                                        ui,
                                        i == popup.selected,
                                        RichText::new(name).monospace(),
                                    );
                                    ui.weak(clip(value, 40));
                                    r
                                });
                                if i == popup.selected && (moved || opening) {
                                    item.inner.scroll_to_me(None);
                                }
                                if item.inner.clicked() {
                                    popup.selected = i;
                                    accept = true;
                                }
                            }
                        });
                });
            });
    }

    if accept && showing {
        let pick = &suggestions[popup.selected].0;
        let index = match (context, word) {
            (Some((start, _, end, _)), _) => insert(text, start, end, pick),
            (None, Some((start, cursor_byte, _))) => {
                text.replace_range(start..cursor_byte, pick);
                text[..start + pick.len()].chars().count()
            }
            (None, None) => {
                pick.clone_into(text);
                text.chars().count()
            }
        };
        let mut state = output.state;
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(index))));
        state.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
        response.mark_changed();
        popup = Popup::default();
    } else {
        popup.visible = showing;
    }
    if focused {
        ui.data_mut(|d| d.insert_temp(popup_id, popup));
    } else {
        ui.data_mut(|d| d.remove::<Popup>(popup_id));
    }

    let mut edited = false;
    response.context_menu(|ui| {
        let chars = ui.data(|d| d.get_temp(kept)).flatten();
        edited = selection_menu(ui, id, text, chars);
    });
    if edited {
        response.mark_changed();
    }

    // A URL's preview also fills its path variables, which only the caller has.
    if !focused && text.contains("{{") && lang != Some(Lang::Url) {
        response = response.on_hover_ui(|ui| {
            let mut missing = Vec::new();
            let resolved = model::resolve(text, vars, &mut missing);
            missing.retain(|n| !n.starts_with('?'));
            ui.label(RichText::new(clip(&resolved, 400)).monospace());
            if !missing.is_empty() {
                ui.colored_label(UNDEFINED, format!("Undefined: {}", missing.join(", ")));
            }
        });
    }
    response
}

/// The right-click menu, over the selection as char indices (start, end). Returns whether
/// the text changed.
fn selection_menu(ui: &mut egui::Ui, id: Id, text: &mut String, chars: Option<[usize; 2]>) -> bool {
    let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(b, _)| b);
    let bytes = chars.map(|[a, b]| byte(a)..byte(b));
    let selected = bytes.clone().map(|r| text[r].to_owned());
    let has = selected.is_some();
    let ctx = ui.ctx().clone();
    // Back in the field with `chars` selected, as a native menu leaves it.
    let refocus = |chars: Option<[usize; 2]>| {
        let mut state = egui::TextEdit::load_state(&ctx, id).unwrap_or_default();
        if let Some([a, b]) = chars {
            let range = CCursorRange::two(CCursor::new(a), CCursor::new(b));
            state.cursor.set_char_range(Some(range));
        }
        state.store(&ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
        ctx.request_repaint();
    };
    let cut = (ui.add_enabled(has, menu_item(ui, Some(icon::SCISSORS), t("Cut")))).clicked();
    let copy = (ui.add_enabled(has, menu_item(ui, Some(icon::COPY), t("Copy")))).clicked();
    // Only the platform reads the clipboard: it answers with a paste event, which the
    // field, focused again with the selection, takes like Ctrl+V.
    if ui
        .add(menu_item(ui, Some(icon::PASTE), t("Paste")))
        .clicked()
    {
        refocus(chars);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
    if (ui.add(menu_item(ui, Some(icon::SELECT_ALL), t("Select all")))).clicked() {
        refocus(Some([0, text.chars().count()]));
    }
    ui.separator();
    // No icon says these exactly: their room is left blank, the text in line.
    let encode = menu_item(ui, None, t("Encode URI component"));
    let encode = ui.add_enabled(has, encode).clicked();
    let decode = menu_item(ui, None, t("Decode URI component"));
    let decode = ui.add_enabled(has, decode).clicked();
    set_as_variable(ui, selected.as_deref());

    let Some(selected) = selected else {
        return false;
    };
    if cut || copy {
        ctx.copy_text(selected.clone());
    }
    let new = if cut {
        String::new()
    } else if encode {
        encode_component(&selected)
    } else if let Some(decoded) = decode.then(|| decode_component(&selected)) {
        let Some(decoded) = decoded else {
            let why = t("Not decoded: the selection isn't valid URI encoding");
            hand(&ctx, Picked::Status(why.into()));
            return false;
        };
        decoded
    } else {
        if copy {
            refocus(chars);
        }
        return false;
    };
    let (Some([start, _]), Some(bytes)) = (chars, bytes) else {
        return false;
    };
    text.replace_range(bytes, &new);
    // The replacement stays selected, so a decode can be undone by an encode.
    refocus(Some([start, start + new.chars().count()]));
    true
}

/// "Set as variable in …" for each scope offered, storing `selected`; disabled without it.
fn set_as_variable(ui: &mut egui::Ui, selected: Option<&str>) {
    let ctx = ui.ctx().clone();
    let scopes: Scopes = ctx
        .data(|d| d.get_temp(Id::new(SCOPES)))
        .unwrap_or_default();
    if !scopes.is_empty() {
        ui.separator();
    }
    // Like Postman, the selection stays as it is rather than becoming `{{name}}`: the same
    // action from a read-only response can't replace anything, and the value is often
    // wanted as is (a token for other requests) without this request turning unsaved.
    for (env, names) in scopes {
        let scope = env.as_deref().unwrap_or(t("Globals"));
        let mut name = None;
        ui.add_enabled_ui(selected.is_some(), |ui| {
            let title = tf("Set as variable in {}", &[&scope]);
            ui.menu_button(menu_title(ui, icon::VARIABLE, &title), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for n in &names {
                            if ui.button(n.as_str()).clicked() {
                                name = Some(Some(n.clone()));
                            }
                        }
                    });
                if !names.is_empty() {
                    ui.separator();
                }
                if ui
                    .add(menu_item(ui, Some(icon::PLUS), t("New variable…")))
                    .clicked()
                {
                    name = Some(None);
                }
            })
        });
        if let (Some(name), Some(value)) = (name, selected) {
            let value = value.to_owned();
            hand(&ctx, Picked::Set { env, name, value });
        }
    }
}

const GRAB: &str = "label-grab";
const GRABBED: &str = "label-grabbed";
const SELECTED: &str = "label-selected";
const MENU_TEXT: &str = "label-menu-text";

/// Keeps track of the text selected in labels drawn after it in this frame (the response
/// body), for `label_menu`. egui keeps a label selection to itself and hands it out only
/// as a copy to the clipboard, and a right-click on a label collapses it before any menu
/// opens. So while there is a selection each frame sends egui a Copy, and `LabelGrab`
/// takes the copy back out of the output before it reaches the clipboard; a right-click
/// keeps what the frames before it saw.
pub fn track_label_selection(ui: &egui::Ui) {
    let ctx = ui.ctx();
    // egui copies a whole label when nothing in it is selected, so the copy can't tell a
    // click from a selected line: what made the selection is followed here instead. A
    // click leaves none; a drag, a double or triple click or a shift-click make one.
    let mut selected: bool = ctx.data(|d| d.get_temp(Id::new(SELECTED))).unwrap_or(false);
    let (pressed, right, copying) = ui.input(|i| {
        let p = &i.pointer;
        if p.button_pressed(PointerButton::Primary) {
            selected = i.modifiers.shift;
        }
        let moved =
            (p.press_origin().zip(p.interact_pos())).is_some_and(|(a, b)| a.distance(b) > 2.0);
        selected |= p.primary_down() && moved;
        selected |= p.button_double_clicked(PointerButton::Primary)
            || p.button_triple_clicked(PointerButton::Primary);
        let copying = (i.events.iter()).any(|e| matches!(e, egui::Event::Copy | egui::Event::Cut));
        (
            p.any_pressed(),
            p.button_pressed(PointerButton::Secondary),
            copying,
        )
    });
    ctx.data_mut(|d| d.insert_temp(Id::new(SELECTED), selected));
    if right && ui.rect_contains_pointer(ui.max_rect()) {
        let text: Option<String> = ctx.data(|d| d.get_temp(Id::new(GRABBED))).flatten();
        ctx.data_mut(|d| d.insert_temp(Id::new(MENU_TEXT), text));
    }
    // A press moves the selection; the user's own copy goes to the clipboard untouched.
    if pressed || copying {
        return;
    }
    let selecting = (ctx.plugin::<egui::text_selection::LabelSelectionState>())
        .lock()
        .has_selection();
    if !(selected && selecting) {
        ctx.data_mut(|d| d.remove_temp::<Option<String>>(Id::new(GRABBED)));
        return;
    }
    if ctx.plugin_opt::<LabelGrab>().is_none() {
        ctx.add_plugin(LabelGrab);
    }
    ctx.input_mut(|i| i.events.push(egui::Event::Copy));
    ctx.data_mut(|d| d.insert_temp(Id::new(GRAB), true));
}

/// See `track_label_selection`.
struct LabelGrab;

impl egui::Plugin for LabelGrab {
    fn debug_name(&self) -> &'static str {
        "LabelGrab"
    }

    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        if !ctx
            .data_mut(|d| d.remove_temp::<bool>(Id::new(GRAB)))
            .unwrap_or(false)
        {
            return;
        }
        // The label selection's copy is made at the end of the pass, so it comes last; a
        // focused text field may have copied its own selection on the same Copy before it.
        let mut copied = None;
        (output.platform_output.commands).retain(|c| match c {
            egui::OutputCommand::CopyText(text) => {
                copied = Some(text.clone());
                false
            }
            _ => true,
        });
        ctx.data_mut(|d| d.insert_temp(Id::new(GRABBED), copied));
    }
}

/// The right-click menu of labels tracked by `track_label_selection`: what was selected
/// when it opened, to set as a variable.
pub fn label_menu(ui: &mut egui::Ui) {
    let text: Option<String> = ui.data(|d| d.get_temp(Id::new(MENU_TEXT))).flatten();
    match &text {
        Some(text) => ui.label(RichText::new(clip(text, 60)).monospace().weak()),
        None => ui.weak(t("Select text to set it as a variable")),
    };
    // First, as in Postman's and every text menu: right-click replaced the copy menu the
    // selection would otherwise have had.
    if let Some(text) = &text
        && ui.add(menu_item(ui, Some(icon::COPY), t("Copy"))).clicked()
    {
        ui.ctx().copy_text(text.clone());
        ui.close();
    }
    set_as_variable(ui, text.as_deref());
}

fn hand(ctx: &egui::Context, picked: Picked) {
    ctx.data_mut(|d| d.insert_temp(Id::new(PICKED), Some(picked)));
}

fn highlight(
    text: &str,
    spans: &[(Range<usize>, bool)],
    font: &FontId,
    lang: Option<Lang>,
    visuals: &egui::Visuals,
) -> LayoutJob {
    let mut colors = vec![visuals.text_color(); text.len()];
    if let Some(lang) = lang {
        syntax::paint(&mut colors, text, lang, visuals);
    }
    // Variables over the code: `"{{token}}"` reads as a variable, not as a string.
    for (span, known) in spans {
        colors[span.clone()].fill(if *known { DEFINED } else { UNDEFINED });
    }
    syntax::job(text, &colors, font)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A variable inside a JSON string shows as a variable, defined or not, with the
    /// string's colour on either side of it; an unclosed `{{` is just text.
    #[test]
    fn variables_are_coloured_over_the_code() {
        let vars = HashMap::from([("v".to_owned(), "1".to_owned())]);
        let visuals = egui::Visuals::dark();
        let text = r#"{"a":"x{{v}}y{{w}}","b":"{{"}"#;
        let job = highlight(
            text,
            &var_spans(text, &vars),
            &FontId::monospace(12.0),
            Some(Lang::Json),
            &visuals,
        );
        let runs: Vec<(&str, Color32)> = (job.sections.iter())
            .map(|s| {
                (
                    &text[s.byte_range.start.0..s.byte_range.end.0],
                    s.format.color,
                )
            })
            .collect();
        let str = syntax::color(crate::workbench::syntax::Kind::Str, &visuals);
        let key = syntax::color(crate::workbench::syntax::Kind::Key, &visuals);
        assert_eq!(
            runs[1..8],
            [
                ("\"a\"", key),
                (":", visuals.weak_text_color()),
                ("\"x", str),
                ("{{v}}", DEFINED),
                ("y", str),
                ("{{w}}", UNDEFINED),
                ("\"", str),
            ]
        );
        assert_eq!(runs[runs.len() - 2], ("\"{{\"", str));
    }
}
