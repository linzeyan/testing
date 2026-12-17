use apitool_core::i18n::t;
use apitool_core::model::KeyValue;
use apitool_core::workbench::editor::{BULK_HINT, from_bulk, to_bulk};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::varfield::{self, Completing, var_field};

pub enum KvEvent {
    Changed,
}

struct Row {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    description: Entity<InputState>,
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
        if self.quiet || !matches!(event, InputEvent::Change) {
            return;
        }
        let id = field.entity_id();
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

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.id).into()
    }

    fn line(
        &self,
        ix: Option<usize>,
        row: &Row,
        vars: &std::collections::HashMap<String, String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(16.)).flex_none().child(check))
            .child(div().w(relative(0.3)).child(Input::new(&row.key).small()))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(var_field(
                        &row.value,
                        Input::new(&row.value).small(),
                        vars,
                        &self.completing,
                        row.value.read(cx).focus_handle(cx).is_focused(window),
                        cx,
                    ))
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
                .flex()
                .flex_col()
                .gap_1()
                .child(top)
                .child(Textarea::new(bulk).h(px(160.)));
        }
        let muted = cx.theme().muted_foreground;
        let title = |text: &str| div().text_xs().text_color(muted).child(text.to_owned());
        let titles = div()
            .flex()
            .gap_2()
            .child(div().w(px(16.)).flex_none())
            .child(div().w(relative(0.3)).child(title(t("Key"))))
            .child(div().flex_1().child(title(t("Value"))))
            .when(self.describe, |line| {
                line.child(div().w(relative(0.25)).child(title(t("Description"))))
            })
            .child(div().w(px(24.)).flex_none());
        let vars = (self.vars.clone()).unwrap_or_else(|| varfield::all_vars(cx));
        let lines: Vec<Div> = (self.rows.iter().enumerate())
            .map(|(ix, row)| self.line(Some(ix), row, &vars, window, cx))
            .collect();
        let blank = self.line(None, &self.blank, &vars, window, cx);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(top)
            .when(!self.rows.is_empty(), |table| table.child(titles))
            .children(lines)
            .when(!self.fixed, |table| table.child(blank))
    }
}
