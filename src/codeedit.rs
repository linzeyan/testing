//! What the code editors (bodies, scripts, GraphQL, JWT parts) do beyond egui's TextEdit,
//! with VS Code's keys: toggle comment, format, move, copy and delete lines, indent the
//! selected lines, keep the indent on Enter, copy or cut the line with nothing selected,
//! and find and replace in a box at the editor's top right.
//!
//! The text commands are `workbench::codeedit`'s, shared with the GPUI edition.
//! `take_keys` runs before the app's own shortcuts: egui matches a shortcut ignoring extra
//! Shift and Alt, so ⌘⇧K would also be ⌘K (Switch) and ⌘⌥F would be ⌘F (find in the
//! response) if the app looked first.

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::{
    self, Color32, Event, Id, Key, Modifiers, text::CCursor, text::CCursorRange, text::LayoutJob,
};

use crate::app::{find_options, icon_button};
use crate::i18n::{t, tf};
use crate::icons as icon;
use crate::workbench::codeedit::*;
use crate::workbench::response::{MAX_HITS, hits, pattern};
use crate::workbench::syntax::Lang;

/// A key the editor acts on, kept from `take_keys` until it draws.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cmd {
    Find,
    Replace,
    Comment,
    DeleteLines,
}

/// The find box of one editor.
#[derive(Clone, Default)]
struct Find {
    open: bool,
    replace: bool,
    query: String,
    with: String,
    case: bool,
    word: bool,
    regex: bool,
    current: usize,
    /// Put the cursor in the query on the next draw.
    focus: bool,
    /// Select the current match in the editor and bring it into view.
    show: bool,
}

/// Which editor each focusable part belongs to: the editor itself and its find fields.
fn owners(ctx: &egui::Context) -> HashMap<Id, Id> {
    ctx.data(|d| d.get_temp(Id::new("code-edit-owners")))
        .unwrap_or_default()
}

fn own(ctx: &egui::Context, part: Id, editor: Id) {
    let mut map = owners(ctx);
    if map.get(&part) != Some(&editor) {
        map.insert(part, editor);
        ctx.data_mut(|d| d.insert_temp(Id::new("code-edit-owners"), map));
    }
}

/// Removes a key press with exactly these modifiers: egui's own matching would take
/// ⌥↑ for ⇧⌥↑ too.
fn take(i: &mut egui::InputState, mods: Modifiers, key: Key) -> bool {
    let at = i.events.iter().position(|e| {
        matches!(e, Event::Key { key: k, pressed: true, modifiers, .. }
            if *k == key && modifiers.matches_exact(mods))
    });
    at.map(|n| i.events.remove(n)).is_some()
}

const SHIFT_ALT: Modifiers = Modifiers::SHIFT.plus(Modifiers::ALT);

/// VS Code's replace key: ⌥⌘F on a Mac, Ctrl+H elsewhere (Ctrl+H deletes a character in a
/// Mac text field).
/// `replace_key` as the tooltips show keys.
fn replace_label(ctx: &egui::Context) -> String {
    let (mods, key) = replace_key(ctx);
    ctx.format_shortcut(&egui::KeyboardShortcut::new(mods, key))
}

pub fn replace_key(ctx: &egui::Context) -> (Modifiers, Key) {
    match ctx.os() {
        egui::os::OperatingSystem::Mac => (Modifiers::COMMAND.plus(Modifiers::ALT), Key::F),
        _ => (Modifiers::CTRL, Key::H),
    }
}

/// Before the app's shortcuts: while a code editor (or its find box) has the focus, the
/// keys it shares with them are its own.
pub fn take_keys(ctx: &egui::Context) {
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return;
    };
    let Some(editor) = owners(ctx).get(&focused).copied() else {
        return;
    };
    let in_editor = focused == editor;
    let (rmods, rkey) = replace_key(ctx);
    let cmds = ctx.input_mut(|i| {
        let mut cmds = Vec::new();
        // The longer chords first: ⌥⌘F also reads as ⌘F.
        if take(i, rmods, rkey) {
            cmds.push(Cmd::Replace);
        }
        if take(i, Modifiers::COMMAND, Key::F) {
            cmds.push(Cmd::Find);
        }
        if in_editor && take(i, Modifiers::COMMAND, Key::Slash) {
            cmds.push(Cmd::Comment);
        }
        if in_editor && take(i, Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::K) {
            cmds.push(Cmd::DeleteLines);
        }
        cmds
    });
    if !cmds.is_empty() {
        ctx.data_mut(|d| d.insert_temp(editor.with("cmds"), cmds));
    }
}

fn selection(ctx: &egui::Context, id: Id, text: &str) -> Sel {
    let n = text.chars().count();
    let range = egui::TextEdit::load_state(ctx, id).and_then(|s| s.cursor.char_range());
    range.map_or((n, n), |r| {
        let r = r.as_sorted_char_range();
        (r.start.0.min(n), r.end.0.min(n))
    })
}

fn select(ctx: &egui::Context, id: Id, (start, end): Sel) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(start),
        CCursor::new(end),
    )));
    state.store(ctx, id);
}

/// Just before the editor `id` shows `text`: its keys, a command from `take_keys`, a copy
/// or cut of the line. True when the text changed.
pub fn before(ui: &mut egui::Ui, id: Id, text: &mut String, lang: Option<Lang>) -> bool {
    let ctx = ui.ctx().clone();
    own(&ctx, id, id);
    let cmds: Vec<Cmd> = ctx
        .data_mut(|d| d.remove_temp(id.with("cmds")))
        .unwrap_or_default();
    let focused = ctx.memory(|m| m.has_focus(id));
    let mut find: Find = ctx
        .data(|d| d.get_temp(id.with("find")))
        .unwrap_or_default();
    let asked = cmds.iter().any(|c| matches!(c, Cmd::Find | Cmd::Replace));
    for cmd in &cmds {
        if let Cmd::Find | Cmd::Replace = cmd {
            // The selection, if it is on one line, is what to look for.
            let sel = selection(&ctx, id, text);
            let picked = text
                .chars()
                .skip(sel.0)
                .take(sel.1 - sel.0)
                .collect::<String>();
            if focused && !picked.is_empty() && !picked.contains('\n') {
                find.query = picked;
            }
            (find.open, find.focus) = (true, true);
            find.replace |= *cmd == Cmd::Replace;
        }
    }
    if asked {
        ctx.data_mut(|d| d.insert_temp(id.with("find"), find));
    }
    if !focused {
        return false;
    }
    let sel = selection(&ctx, id, text);
    let unit = || unit(text, lang);
    let (line, block) = comments(lang);
    let mut edit: Option<Edit> = None;
    let mut status: Option<String> = None;
    for cmd in cmds {
        match (cmd, line) {
            (Cmd::Comment, Some(prefix)) => edit = Some(toggle_line_comment(text, sel, prefix)),
            (Cmd::DeleteLines, _) => edit = Some(delete_lines(text, sel)),
            _ => {}
        }
    }
    let multiline = text
        .chars()
        .skip(sel.0)
        .take(sel.1 - sel.0)
        .any(|c| c == '\n');
    ctx.input_mut(|i| {
        if edit.is_some() {
            return;
        }
        // Longer chords before the ones they contain.
        edit = if take(i, SHIFT_ALT, Key::ArrowUp) {
            Some(copy_lines(text, sel, true))
        } else if take(i, SHIFT_ALT, Key::ArrowDown) {
            Some(copy_lines(text, sel, false))
        } else if take(i, Modifiers::ALT, Key::ArrowUp) {
            move_lines(text, sel, true)
        } else if take(i, Modifiers::ALT, Key::ArrowDown) {
            move_lines(text, sel, false)
        } else if take(i, SHIFT_ALT, Key::A) {
            block.map(|b| toggle_block_comment(text, sel, b))
        } else if take(i, SHIFT_ALT, Key::F) {
            match format(text, lang, &unit()) {
                Ok(pretty) if pretty != *text => Some(Edit {
                    sel: (0, 0),
                    text: pretty,
                }),
                Ok(_) => None,
                Err(e) => {
                    status = Some(tf("Not formatted: {}", &[&e]));
                    None
                }
            }
        } else if take(i, Modifiers::COMMAND, Key::CloseBracket) {
            Some(indent(text, sel, &unit()))
        } else if take(i, Modifiers::COMMAND, Key::OpenBracket)
            || take(i, Modifiers::SHIFT, Key::Tab)
        {
            Some(outdent(text, sel, &unit()))
        } else if take(i, Modifiers::NONE, Key::Tab) {
            Some(match multiline {
                true => indent(text, sel, &unit()),
                false => tab(text, sel, &unit()),
            })
        } else if take(i, Modifiers::NONE, Key::Enter) {
            Some(newline(text, sel, &unit()))
        } else {
            None
        };
        // ⌘C / ⌘X with nothing selected: the whole line, as VS Code does.
        if edit.is_none() && sel.0 == sel.1 {
            let at = i
                .events
                .iter()
                .position(|e| matches!(e, Event::Copy | Event::Cut));
            if let Some(n) = at {
                let cut = matches!(i.events.remove(n), Event::Cut);
                let span = line_span(text, sel.0);
                let line = text[span.clone()].to_owned();
                i.events.retain(|e| !matches!(e, Event::Copy | Event::Cut));
                edit = cut.then(|| {
                    let out = format!("{}{}", &text[..span.start], &text[span.end..]);
                    let at = char_of(&out, span.start.min(out.len()));
                    Edit {
                        text: out,
                        sel: (at, at),
                    }
                });
                ctx.copy_text(line);
            }
        }
    });
    if let Some(s) = status {
        ctx.data_mut(|d| d.insert_temp(Id::new("code-edit-status"), s));
    }
    match edit {
        Some(Edit { text: new, sel }) if new != *text => {
            *text = new;
            select(&ctx, id, sel);
            true
        }
        _ => false,
    }
}

/// A message a command left for the status bar (a format that failed), taken once.
pub fn status(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp(Id::new("code-edit-status")))
}

/// The find box's matches in `text`, and which one is current, for `mark`.
pub fn found(ctx: &egui::Context, id: Id, text: &str) -> Option<(Vec<Range<usize>>, usize)> {
    let find: Find = ctx.data(|d| d.get_temp(id.with("find")))?;
    if !find.open || find.query.is_empty() {
        return None;
    }
    let re = pattern(&find.query, find.case, find.word, find.regex).ok()?;
    Some((hits(&re, text), find.current))
}

/// In the editor's layouter: the find box's matches get a background, the current one
/// a stronger one.
pub fn mark(job: &mut LayoutJob, ui: &egui::Ui, (hits, current): &(Vec<Range<usize>>, usize)) {
    use egui::text::{ByteIndex, LayoutSection};
    let current = *current;
    let (all, now) = match ui.visuals().dark_mode {
        true => (
            Color32::from_rgba_unmultiplied(200, 160, 40, 70),
            Color32::from_rgba_unmultiplied(230, 120, 20, 160),
        ),
        false => (
            Color32::from_rgba_unmultiplied(250, 200, 60, 110),
            Color32::from_rgba_unmultiplied(245, 140, 30, 170),
        ),
    };
    let mut sections = Vec::with_capacity(job.sections.len() + hits.len() * 2);
    for s in std::mem::take(&mut job.sections) {
        let (first, end) = (s.byte_range.start.0, s.byte_range.end.0);
        let mut at = first;
        let piece = |r: Range<usize>, leading_space: f32, format: egui::TextFormat| LayoutSection {
            leading_space,
            byte_range: ByteIndex(r.start)..ByteIndex(r.end),
            format,
        };
        // The hits that overlap this section, cut to it.
        for (n, h) in hits.iter().enumerate() {
            if h.end <= at || h.start >= end {
                continue;
            }
            let (from, to) = (h.start.max(at), h.end.min(end));
            let lead = |at: usize| if at == first { s.leading_space } else { 0.0 };
            if from > at {
                sections.push(piece(at..from, lead(at), s.format.clone()));
            }
            let mut format = s.format.clone();
            format.background = if n == current { now } else { all };
            sections.push(piece(from..to, lead(from), format));
            at = to;
        }
        if at < end || first == end {
            let lead = if at == first { s.leading_space } else { 0.0 };
            sections.push(piece(at..end, lead, s.format));
        }
    }
    job.sections = sections;
}

/// After the editor `id` showed `text` (`output`): the find box over its top right,
/// replacing in `text`, and the current match brought into view. True when replacing
/// changed the text.
pub fn after(
    ui: &mut egui::Ui,
    id: Id,
    text: &mut String,
    output: &egui::text_edit::TextEditOutput,
) -> bool {
    let ctx = ui.ctx().clone();
    let Some(mut find) = ctx.data(|d| d.get_temp::<Find>(id.with("find"))) else {
        return false;
    };
    if !find.open {
        return false;
    }
    let query_id = id.with("find-query");
    let with_id = id.with("find-with");
    own(&ctx, query_id, id);
    own(&ctx, with_id, id);
    let re = pattern(&find.query, find.case, find.word, find.regex);
    let found = match (&re, find.query.is_empty()) {
        (Ok(re), false) => hits(re, text),
        _ => Vec::new(),
    };
    if find.current >= found.len() {
        find.current = 0;
    }
    let rect = output.response.response.rect.intersect(ui.clip_rect());
    let mut changed = false;
    let (mut close, mut step): (bool, isize) = (false, 0);
    egui::Area::new(id.with("find-box"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::RIGHT_TOP)
        .fixed_pos(rect.right_top() + egui::vec2(-6.0, 4.0))
        .show(&ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let chevron = match find.replace {
                        true => icon::CHEVRON_DOWN,
                        false => icon::CHEVRON_RIGHT,
                    };
                    if icon_button(ui, chevron, t("Toggle replace"), None)
                        .on_hover_text(tf("Toggle replace ({})", &[&replace_label(ui.ctx())]))
                        .clicked()
                    {
                        find.replace = !find.replace;
                    }
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut find.query)
                            .id(query_id)
                            .hint_text(t("Find"))
                            .desired_width(180.0),
                    );
                    let (enter, escape, shift) = ui.input(|i| {
                        (
                            i.key_pressed(Key::Enter),
                            i.key_pressed(Key::Escape),
                            i.modifiers.shift,
                        )
                    });
                    if edit.lost_focus() && enter {
                        step = if shift { -1 } else { 1 };
                        edit.request_focus();
                    }
                    if std::mem::take(&mut find.focus) {
                        edit.request_focus();
                        let mut state =
                            egui::TextEdit::load_state(ui.ctx(), query_id).unwrap_or_default();
                        let n = find.query.chars().count();
                        state.cursor.set_char_range(Some(CCursorRange::two(
                            CCursor::new(0),
                            CCursor::new(n),
                        )));
                        state.store(ui.ctx(), query_id);
                    }
                    close |= edit.lost_focus() && escape;
                    if edit.changed() {
                        (find.current, find.show) = (0, true);
                    }
                    if find_options(ui, &mut find.case, &mut find.word, &mut find.regex) {
                        (find.current, find.show) = (0, true);
                    }
                    match &re {
                        Err(e) if !find.query.is_empty() => {
                            ui.colored_label(Color32::from_rgb(200, 60, 60), t("bad pattern"))
                                .on_hover_text(e.to_string());
                        }
                        _ if find.query.is_empty() => {}
                        _ => {
                            let n = found.len();
                            let more = if n == MAX_HITS { "+" } else { "" };
                            let at = if n == 0 { 0 } else { find.current + 1 };
                            ui.weak(format!("{at}/{n}{more}"));
                        }
                    }
                    let prev = icon_button(ui, icon::ARROW_UP, t("Prev"), None)
                        .on_hover_text(tf("Previous match ({})", &[&"Shift+Enter"]));
                    let next = icon_button(ui, icon::ARROW_DOWN, t("Next"), None)
                        .on_hover_text(tf("Next match ({})", &[&"Enter"]));
                    step = match (prev.clicked(), next.clicked()) {
                        (true, _) => -1,
                        (_, true) => 1,
                        _ => step,
                    };
                    close |= icon_button(ui, icon::X, t("Close"), None)
                        .on_hover_text(t("Close (Esc)"))
                        .clicked();
                });
                if find.replace {
                    ui.horizontal(|ui| {
                        // Under the query, past the chevron.
                        let side = ui.spacing().interact_size.y;
                        ui.add_space(side + ui.spacing().item_spacing.x);
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut find.with)
                                .id(with_id)
                                .hint_text(t("Replace"))
                                .desired_width(180.0),
                        );
                        let (enter, escape) =
                            ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                        close |= edit.lost_focus() && escape;
                        let one = icon_button(ui, icon::REPLACE, t("Replace"), None)
                            .on_hover_text(t("Replace this match (Enter)"))
                            .clicked()
                            || (edit.lost_focus() && enter);
                        if edit.lost_focus() && enter {
                            edit.request_focus();
                        }
                        let all = icon_button(ui, icon::REPLACE_ALL, t("Replace all"), None)
                            .on_hover_text(t("Replace all"))
                            .clicked();
                        if let (Ok(re), false) = (&re, found.is_empty()) {
                            if all {
                                *text = replace(text, re, &found, &find.with, find.regex);
                                (changed, find.current) = (true, 0);
                            } else if one {
                                let r = found[find.current].clone();
                                *text = replace(text, re, &[r], &find.with, find.regex);
                                // The next match is now at this index.
                                (changed, find.show) = (true, true);
                            }
                        }
                    });
                }
            });
        });
    let n = found.len();
    if n > 0 && step != 0 {
        find.current = (find.current as isize + step).rem_euclid(n as isize) as usize;
        find.show = true;
    }
    if find.show && !changed && n > 0 {
        find.show = false;
        let r = &found[find.current.min(n - 1)];
        let (start, end) = (char_of(text, r.start), char_of(text, r.end));
        select(&ctx, id, (start, end));
        let top = output.galley.pos_from_cursor(CCursor::new(start));
        let bottom = output.galley.pos_from_cursor(CCursor::new(end));
        let at = top.union(bottom).translate(output.galley_pos.to_vec2());
        ui.scroll_to_rect(at, Some(egui::Align::Center));
    }
    if close {
        find.open = false;
        ctx.memory_mut(|m| m.request_focus(id));
    }
    ctx.data_mut(|d| d.insert_temp(id.with("find"), find));
    changed
}
