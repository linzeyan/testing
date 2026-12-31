use apitool_core::i18n::{t, tf};
use apitool_core::model::KeyValue;
use apitool_core::workbench::editor::{BULK_HINT, CONTENT_TYPES, HEADER_NAMES, from_bulk, to_bulk};
use apitool_core::workbench::vars::suggest_words;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::rows::rows_in_view;
use crate::varfield::{self, Completing, var_field};

pub enum KvEvent {
    Changed,
    /// A row's file was chosen; `Changed` follows.
    Picked(String),
}

struct Row {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    description: Entity<InputState>,
}

/// A row held by its grip, from the table `table`.
#[derive(Clone)]
struct KvDrag {
    table: SharedString,
    ix: usize,
    label: SharedString,
}

impl Render for KvDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(self.label.clone())
    }
}

/// A key/value grid with a trailing blank row that becomes a row when typed into, and a
/// bulk edit of `key: value` lines; the egui edition's `kv_table`.
pub struct KvTable {
    id: SharedString,
    rows: Vec<Row>,
    blank: Row,
    describe: bool,
    /// Keys come from elsewhere (path variables from the URL): no adding, removing,
    /// ticking or renaming.
    fixed: bool,
    hints: (SharedString, SharedString),
    /// Each row's value can be a file picked, as `@path` (multipart parts).
    files: bool,
    /// A request's headers: names complete, and a Content-Type's value.
    headers: bool,
    /// The key column's share of the row.
    key_share: f32,
    /// What the field being typed in completes to.
    suggest: Option<(EntityId, Vec<(String, String)>)>,
    /// Rows from above, as (where from, row), greyed under the table.
    inherited: Vec<(String, KeyValue)>,
    bulk: Option<Entity<TextareaState>>,
    /// Set while the table writes its own fields, whose events aren't edits.
    quiet: bool,
    /// Values hidden, as secrets are until shown; no bulk edit then, it would show them.
    masked: bool,
    /// What `{{…}}` is here; `None`: the window's variables.
    vars: Option<std::collections::HashMap<String, String>>,
    completing: Completing,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<KvEvent> for KvTable {}

impl KvTable {
    pub fn new(
        id: impl Into<SharedString>,
        describe: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            id: id.into(),
            rows: Vec::new(),
            blank: Self::blank(window, cx),
            describe,
            fixed: false,
            hints: (t("Key").into(), t("Value").into()),
            files: false,
            headers: false,
            key_share: 0.3,
            suggest: None,
            inherited: Vec::new(),
            bulk: None,
            quiet: false,
            masked: false,
            vars: None,
            completing: Completing::default(),
            _subscriptions: Vec::new(),
        };
        this.hint_blank(window, cx);
        this
    }

    pub fn fixed(mut self, _: &mut Window, cx: &mut Context<Self>) -> Self {
        self.fixed = true;
        self.quiet = true;
        for row in &self.rows {
            row.key.update(cx, |k, cx| k.set_disabled(true, cx));
        }
        self.quiet = false;
        self
    }

    pub fn files(mut self) -> Self {
        self.files = true;
        self
    }

    /// For keys longer than their values, as an assert's path is.
    pub fn wide_key(mut self) -> Self {
        self.key_share = 0.5;
        self
    }

    pub fn completes_headers(mut self) -> Self {
        self.headers = true;
        self
    }

    /// Placeholders of the blank row, for tables whose columns mean something else.
    pub fn hints(
        mut self,
        key: impl Into<SharedString>,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        self.hints = (key.into(), value.into());
        self.hint_blank(window, cx);
        self
    }

    fn hint_blank(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (key, value) = self.hints.clone();
        let describe = t("Description");
        self.blank
            .key
            .update(cx, |i, cx| i.set_placeholder(key, window, cx));
        self.blank
            .value
            .update(cx, |i, cx| i.set_placeholder(value, window, cx));
        self.blank
            .description
            .update(cx, |i, cx| i.set_placeholder(describe, window, cx));
    }

    fn blank(window: &mut Window, cx: &mut Context<Self>) -> Row {
        let row = Row {
            enabled: true,
            key: cx.new(|cx| InputState::new(window, cx)),
            value: cx.new(|cx| InputState::new(window, cx).context_menu(false)),
            description: cx.new(|cx| InputState::new(window, cx)),
        };
        for field in [&row.key, &row.value, &row.description] {
            let sub = cx.subscribe_in(field, window, Self::field_event);
            cx.on_release(move |_, _| drop(sub)).detach();
        }
        row
    }

    fn new_row(&self, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let row = Self::blank(window, cx);
        if self.masked {
            row.value.update(cx, |v, cx| v.set_masked(true, window, cx));
        }
        row
    }

    pub fn set_masked(&mut self, masked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.masked == masked {
            return;
        }
        self.masked = masked;
        for row in self.rows.iter().chain([&self.blank]) {
            row.value
                .update(cx, |v, cx| v.set_masked(masked, window, cx));
        }
        if masked {
            self.bulk = None;
        }
        cx.notify();
    }

    pub fn set_vars(
        &mut self,
        vars: Option<std::collections::HashMap<String, String>>,
        cx: &mut Context<Self>,
    ) {
        if self.vars != vars {
            self.vars = vars;
            cx.notify();
        }
    }

    /// Puts the cursor in row `row` (the blank row past the last), column `col`.
    pub fn focus_cell(&self, row: usize, col: usize, window: &mut Window, cx: &mut App) {
        let r = self.rows.get(row).unwrap_or(&self.blank);
        let field = [&r.key, &r.value][col.min(1)];
        field.update(cx, |f, cx| f.focus(window, cx));
    }

    #[cfg(test)]
    pub fn masked(&self, row: usize, cx: &App) -> bool {
        self.rows[row].value.read(cx).presentation().is_masked()
    }

    fn field_event(
        &mut self,
        field: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quiet {
            return;
        }
        let id = field.entity_id();
        if let InputEvent::PressEnter { .. } = event {
            let first = (self.suggest.as_ref())
                .filter(|(at, _)| *at == id)
                .and_then(|(_, words)| words.first())
                .map(|(word, _)| word.clone());
            if let Some(word) = first {
                self.take(field.clone(), word, window, cx);
            }
            return;
        }
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let b = &self.blank;
        if [&b.key, &b.value, &b.description]
            .iter()
            .any(|f| f.entity_id() == id)
        {
            let typed = !field.read(cx).value().is_empty();
            if !typed {
                return;
            }
            let blank = self.new_row(window, cx);
            let promoted = std::mem::replace(&mut self.blank, blank);
            self.rows.push(promoted);
            self.hint_blank(window, cx);
        }
        self.suggest_for(field, cx);
        cx.emit(KvEvent::Changed);
        cx.notify();
    }

    /// What a request's header name, or a Content-Type's value, completes to as typed.
    fn suggest_for(&mut self, field: &Entity<InputState>, cx: &App) {
        self.suggest = None;
        if !self.headers {
            return;
        }
        let id = field.entity_id();
        let text = field.read(cx).value().to_string();
        let words = self.rows.iter().find_map(|r| {
            if r.key.entity_id() == id {
                return Some(HEADER_NAMES);
            }
            let content_type = r
                .key
                .read(cx)
                .value()
                .trim()
                .eq_ignore_ascii_case("content-type");
            (r.value.entity_id() == id && content_type).then_some(CONTENT_TYPES)
        });
        let found = words.map_or_else(Vec::new, |words| suggest_words(&text, words));
        if !found.is_empty() {
            self.suggest = Some((id, found));
        }
    }

    fn take(
        &mut self,
        field: Entity<InputState>,
        word: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.suggest = None;
        field.update(cx, |f, cx| f.set_value(word, window, cx));
        cx.emit(KvEvent::Changed);
        cx.notify();
    }

    /// A field's input, for tests to type into: `row` None is the blank row; `col` 0 key,
    /// 1 value, 2 description.
    #[cfg(test)]
    pub fn field(&self, row: Option<usize>, col: usize) -> EntityId {
        let r = row.map_or(&self.blank, |ix| &self.rows[ix]);
        [&r.key, &r.value, &r.description][col].entity_id()
    }

    #[cfg(test)]
    pub fn bulk(&self) -> Option<EntityId> {
        self.bulk.as_ref().map(|b| b.entity_id())
    }

    pub fn rows(&self, cx: &App) -> Vec<KeyValue> {
        (self.rows.iter())
            .map(|r| {
                let mut kv = KeyValue::new(r.key.read(cx).value(), r.value.read(cx).value());
                kv.enabled = r.enabled;
                kv.description = r.description.read(cx).value().to_string();
                kv
            })
            .collect()
    }

    /// Shows `rows`, keeping the fields (and the one being typed in) that already hold them.
    pub fn set_rows(&mut self, rows: &[KeyValue], window: &mut Window, cx: &mut Context<Self>) {
        if self.rows(cx) == rows {
            return;
        }
        self.quiet = true;
        self.rows.truncate(rows.len());
        while self.rows.len() < rows.len() {
            let row = self.new_row(window, cx);
            if self.fixed {
                row.key.update(cx, |k, cx| k.set_disabled(true, cx));
            }
            self.rows.push(row);
        }
        for (row, kv) in self.rows.iter_mut().zip(rows) {
            row.enabled = kv.enabled;
            for (field, text) in [
                (&row.key, &kv.key),
                (&row.value, &kv.value),
                (&row.description, &kv.description),
            ] {
                if field.read(cx).value().as_ref() != text.as_str() {
                    let text = text.clone();
                    field.update(cx, |f, cx| f.set_value(text, window, cx));
                }
            }
        }
        if let Some(bulk) = &self.bulk {
            let text = bulk.read(cx).value().to_string();
            if from_bulk(&text, rows) != rows {
                let text = to_bulk(rows);
                bulk.update(cx, |b, cx| b.set_value(text, window, cx));
            }
        }
        self.quiet = false;
        cx.notify();
    }

    /// Rows from above, as (where from, row), shown greyed under the table; Override copies
    /// one into it.
    pub fn set_inherited(&mut self, rows: Vec<(String, KeyValue)>, cx: &mut Context<Self>) {
        if self.inherited != rows {
            self.inherited = rows;
            cx.notify();
        }
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bulk.take().is_some() {
            cx.notify();
            return;
        }
        let text = to_bulk(&self.rows(cx));
        let bulk = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t(BULK_HINT))
                .default_value(text)
        });
        let sub = cx.subscribe_in(&bulk, window, |this, bulk, event, window, cx| {
            if this.quiet || !matches!(event, InputEvent::Change) {
                return;
            }
            let text = bulk.read(cx).value().to_string();
            let rows = from_bulk(&text, &this.rows(cx));
            this.set_rows(&rows, window, cx);
            cx.emit(KvEvent::Changed);
        });
        cx.on_release(move |_, _| drop(sub)).detach();
        self.bulk = Some(bulk);
        cx.notify();
    }

    /// Makes row `ix` upload `path`, as a part's `@path` value.
    pub fn file_picked(
        &mut self,
        ix: usize,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.rows.get(ix) {
            let value = format!("@{path}");
            row.value.update(cx, |v, cx| v.set_value(value, window, cx));
            cx.emit(KvEvent::Picked(path.to_owned()));
            cx.emit(KvEvent::Changed);
            cx.notify();
        }
    }

    fn pick_file(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let picked = crate::body::pick_paths(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(path) = picked.await.into_iter().next() {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.file_picked(ix, &path, window, cx)
                });
            }
        })
        .detach();
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            cx.emit(KvEvent::Changed);
            cx.notify();
        }
    }

    /// Row `from` takes row `to`'s place; past the last row, it goes last.
    fn move_row(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let to = to.min(self.rows.len().saturating_sub(1));
        if from == to || from >= self.rows.len() {
            return;
        }
        let row = self.rows.remove(from);
        self.rows.insert(to, row);
        cx.emit(KvEvent::Changed);
        cx.notify();
    }

    fn override_row(&mut self, kv: KeyValue, window: &mut Window, cx: &mut Context<Self>) {
        let mut rows = self.rows(cx);
        rows.push(KeyValue::new(kv.key, kv.value));
        self.set_rows(&rows, window, cx);
        cx.emit(KvEvent::Changed);
    }

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.id).into()
    }

    /// The completions under the field `field`, while it's the one being typed in.
    fn hints_under(
        &self,
        field: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (at, words) = self.suggest.as_ref()?;
        if *at != field.entity_id() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let items = words.iter().enumerate().map(|(i, (word, about))| {
            let (field, taken) = (field.clone(), word.clone());
            div()
                .id((self.id("hint"), i))
                .flex()
                .gap_2()
                .px_2()
                .py_0p5()
                .text_sm()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .hover(|s| s.bg(cx.theme().accent))
                .child(div().test_text(word.clone()).child(word.clone()))
                .child(div().text_color(muted).child(about.clone()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.take(field.clone(), taken.clone(), window, cx)
                }))
                .test_support()
        });
        let list = div()
            .id(self.id("hints"))
            .min_w(px(240.))
            .p_1()
            .flex()
            .flex_col()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .shadow_md()
            .children(items);
        Some(
            deferred(anchored().snap_to_window().child(list))
                .with_priority(1)
                .into_any_element(),
        )
    }

    /// The grip a row is dragged by, or room for one.
    fn grip(&self, ix: Option<usize>, row: Option<&Row>, cx: &mut Context<Self>) -> AnyElement {
        let (Some(ix), Some(row), false) = (ix, row, self.fixed) else {
            return div().w(px(12.)).flex_none().into_any_element();
        };
        let label: SharedString = row.key.read(cx).value().to_string().into();
        let drag = KvDrag {
            table: self.id.clone(),
            ix,
            label,
        };
        div()
            .id((self.id("grip"), ix))
            .role(Role::Button)
            .w(px(12.))
            .flex_none()
            .text_color(cx.theme().muted_foreground)
            .cursor_grab()
            .child(Icon::new(Lucide::GripVertical).xsmall())
            .tooltip(|window, cx| Tooltip::new(t("Drag to change the order")).build(window, cx))
            .on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
            .test_support()
            .into_any_element()
    }

    fn line(
        &self,
        ix: Option<usize>,
        row: &Row,
        vars: &std::collections::HashMap<String, String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let check = match ix {
            Some(_) if self.fixed => div().size(px(16.)).into_any_element(),
            Some(ix) => Checkbox::new((self.id("on"), ix))
                .checked(row.enabled)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    if let Some(row) = this.rows.get_mut(ix) {
                        row.enabled = *on;
                        cx.emit(KvEvent::Changed);
                        cx.notify();
                    }
                }))
                .into_any_element(),
            None => div().size(px(16.)).into_any_element(),
        };
        let remove = match ix {
            Some(_) if self.fixed => div().w(px(24.)).into_any_element(),
            Some(ix) => Button::new((self.id("remove"), ix))
                .ghost()
                .xsmall()
                .icon(IconName::Delete)
                .tooltip(t("Remove"))
                .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx)))
                .into_any_element(),
            None => div().w(px(24.)).into_any_element(),
        };
        let file = ix.filter(|_| self.files).map(|ix| {
            Button::new((self.id("file"), ix))
                .ghost()
                .xsmall()
                .icon(IconName::FolderOpen)
                .tooltip(t("Choose a file"))
                .on_click(cx.listener(move |this, _, window, cx| this.pick_file(ix, window, cx)))
        });
        let real = ix.map(|_| row);
        let accent = cx.theme().ring;
        let table = self.id.clone();
        let line_id = match ix {
            Some(ix) => ElementId::from((self.id("row"), ix)),
            None => self.id("blank").into(),
        };
        div()
            .id(line_id)
            .flex()
            .items_center()
            .gap_2()
            .when_some(ix.filter(|_| !self.fixed), |line, to| {
                line.drag_over::<KvDrag>(move |s, d, _, _| match d.table == table {
                    true => s.border_t_2().border_color(accent),
                    false => s,
                })
                .on_drop(cx.listener(move |this, d: &KvDrag, _, cx| {
                    if d.table == this.id {
                        cx.stop_propagation();
                        this.move_row(d.ix, to, cx);
                    }
                }))
            })
            .child(self.grip(ix, real, cx))
            .child(div().w(px(16.)).flex_none().child(check))
            .child(
                div()
                    .w(relative(self.key_share))
                    .flex()
                    .flex_col()
                    .child(Input::new(&row.key).small())
                    .children(self.hints_under(&row.key, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(var_field(
                                &row.value,
                                Input::new(&row.value).small(),
                                vars,
                                &self.completing,
                                row.value.read(cx).focus_handle(cx).is_focused(window),
                                cx,
                            ))
                            .children(self.hints_under(&row.value, cx)),
                    )
                    .children(file),
            )
            .when(self.describe, |line| {
                line.child(
                    div()
                        .w(relative(0.25))
                        .child(Input::new(&row.description).small()),
                )
            })
            .child(div().w(px(24.)).flex_none().child(remove))
            .test_support()
            .into_any_element()
    }

    /// The rows from above, greyed in the table's columns, each with where it's from.
    fn inherited_lines(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.inherited.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let cell = |text: &str| {
            div()
                .px(Size::Small.input_px())
                .py_0p5()
                .border_1()
                .border_color(border)
                .rounded(radius)
                .text_sm()
                .text_color(muted)
                .truncate()
                .test_text(text.to_owned())
                .child(text.to_owned())
        };
        let lines = self.inherited.iter().enumerate().map(|(i, (from, kv))| {
            let copied = kv.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(12.)).flex_none())
                .child(div().w(px(16.)).flex_none())
                .child(div().w(relative(self.key_share)).child(cell(&kv.key)))
                .child(div().flex_1().min_w_0().child(cell(&kv.value)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child({
                            let from = tf("from {}", &[from]);
                            div().test_text(from.clone()).child(from)
                        })
                        .child(
                            Button::new((self.id("override"), i))
                                .ghost()
                                .xsmall()
                                .label(t("Override"))
                                .tooltip(t(
                                    "Copies it into the table above: change it there, or uncheck it to leave it out",
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.override_row(copied.clone(), window, cx)
                                })),
                        ),
                )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tf("{} inherited", &[&self.inherited.len()])),
                )
                .children(lines),
        )
    }
}

impl Render for KvTable {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.bulk.is_some() {
            true => t("Key-Value Edit"),
            false => t("Bulk Edit"),
        };
        let toggle = Button::new(self.id("bulk"))
            .ghost()
            .xsmall()
            .label(label)
            .toggled(self.bulk.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_bulk(window, cx)));
        let top = div()
            .flex()
            .justify_end()
            .when(!self.fixed && !self.masked, |top| top.child(toggle));
        if let Some(bulk) = &self.bulk {
            return div()
                .id(self.id("table"))
                .flex()
                .flex_col()
                .gap_1()
                .child(top)
                .child(Textarea::new(bulk).h(px(160.)));
        }
        let muted = cx.theme().muted_foreground;
        let inset = Size::Small.input_px() + px(1.);
        let title = |id: SharedString, text: &str| {
            div()
                .id(id)
                .ml(inset)
                .text_xs()
                .text_color(muted)
                .child(text.to_owned())
                .test_support()
        };
        let titles = div()
            .flex()
            .gap_2()
            .child(div().w(px(12.)).flex_none())
            .child(div().w(px(16.)).flex_none())
            .child(
                div()
                    .w(relative(self.key_share))
                    .child(title(self.id("title-key"), t("Key"))),
            )
            .child(
                div()
                    .flex_1()
                    .child(title(self.id("title-value"), t("Value"))),
            )
            .when(self.describe, |line| {
                line.child(
                    div()
                        .w(relative(0.25))
                        .child(title(self.id("title-description"), t("Description"))),
                )
            })
            .child(div().w(px(24.)).flex_none());
        let vars = (self.vars.clone()).unwrap_or_else(|| varfield::all_vars(cx));
        let blank = self.line(None, &self.blank, &vars, window, cx);
        let typing = self.rows.iter().position(|r| {
            [&r.key, &r.value, &r.description]
                .iter()
                .any(|f| f.read(cx).focus_handle(cx).is_focused(window))
        });
        let this = cx.entity();
        let lines = rows_in_view(self.rows.len(), rems(0.25), move |ix, window, cx| {
            this.update(cx, |this, cx| match this.rows.get(ix) {
                Some(row) => this.line(Some(ix), row, &vars, window, cx),
                None => Empty.into_any_element(),
            })
        })
        .keep(typing);
        let last = self.rows.len();
        div()
            .id(self.id("table"))
            .flex()
            .flex_col()
            .gap_1()
            .on_drop(cx.listener(move |this, d: &KvDrag, _, cx| {
                if d.table == this.id {
                    this.move_row(d.ix, last, cx);
                }
            }))
            .child(top)
            .when(!self.rows.is_empty(), |table| {
                table.child(titles).child(lines)
            })
            .when(!self.fixed, |table| table.child(blank))
            .children(self.inherited_lines(cx))
    }
}
