use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use apitool_core::graphql::{self, Field, Input, Operation, Schema};
use apitool_core::i18n::{t, tf};
use apitool_core::model::Body;
use apitool_core::workbench::body::json_error;
use apitool_core::workbench::editor::{VarLine, form_lines};
use apitool_core::workbench::palette::ORANGE;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, Input as TextInput, InputEvent, InputState, Rope,
    RopeExt as _,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, TextEdit,
};

use crate::body::said;
use crate::theme;
use crate::window::ApiWindow;

/// The GraphQL query's fields, each holding its own copy of the draft's query.
pub struct GqlFields {
    pub query: Entity<EditorState>,
    pub variables: Entity<EditorState>,
    pub filter: Entity<InputState>,
    /// The variables form's text fields, by the variable's path.
    vars: HashMap<Vec<String>, (Entity<InputState>, Subscription)>,
    /// Schema rows opened, and sections closed (open at first).
    toggled: HashSet<String>,
}

impl GqlFields {
    pub fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> (Self, Vec<Subscription>) {
        let fields = Rc::new(QueryFields(cx.weak_entity()));
        let query = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("graphql")
                .line_number(true)
                .placeholder(t(
                    "Fetch the schema and click a field →\nor type a query here: its fields complete as you type.",
                ));
            state.lsp_mut().completion_provider = Some(fields);
            state
        });
        let variables = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .placeholder("{ \"id\": \"{{userId}}\" }")
        });
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t("Filter fields")));
        let subscriptions = vec![
            cx.subscribe_in(&query, window, ApiWindow::gql_query_event),
            cx.subscribe_in(&variables, window, ApiWindow::gql_variables_event),
            cx.subscribe_in(&filter, window, ApiWindow::gql_filter_event),
        ];
        let fields = Self {
            query,
            variables,
            filter,
            vars: HashMap::new(),
            toggled: HashSet::new(),
        };
        (fields, subscriptions)
    }

    /// The variables form's field for the variable at `path`, for tests to type into.
    #[cfg(test)]
    pub fn var_field(&self, path: &[&str]) -> Option<EntityId> {
        let path: Vec<String> = path.iter().map(|p| p.to_string()).collect();
        self.vars.get(&path).map(|(f, _)| f.entity_id())
    }
}

/// Completes the query's field names from the fetched schema.
struct QueryFields(WeakEntity<ApiWindow>);

impl CompletionProvider for QueryFields {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let items = self.0.upgrade().and_then(|view| {
            let schema = view.read(cx).wb.explorer.schema.as_ref()?.as_ref().ok()?;
            let (start, fields) = schema.complete(&text.to_string(), offset)?;
            let range = lsp_types::Range {
                start: text.offset_to_position(start),
                end: text.offset_to_position(offset),
            };
            let item = |(name, detail): (String, String)| CompletionItem {
                label: name.clone(),
                detail: Some(detail),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: name,
                })),
                ..Default::default()
            };
            Some(fields.into_iter().map(item).collect())
        });
        Task::ready(Ok(CompletionResponse::Array(items.unwrap_or_default())))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        (new_text.chars().last()).is_some_and(|c| c == '_' || c.is_ascii_alphanumeric())
    }
}

fn line_label(line: &VarLine) -> String {
    let name = &line.path[line.path.len() - 1];
    match line.path.len() {
        1 => format!("${name} {}", line.ty),
        _ => format!("{name} {}", line.ty),
    }
}

/// What a click on a field in the explorer does.
fn click_hint(replace: bool) -> &'static str {
    match replace {
        true => t("Click to replace the query with this field."),
        false => t("Click to add this field to the query."),
    }
}

impl ApiWindow {
    fn graphql_mut(&mut self) -> Option<(&mut String, &mut String)> {
        match &mut self.wb.open.as_mut()?.draft.body {
            Body::GraphQL { query, variables } => Some((query, variables)),
            _ => None,
        }
    }

    fn gql_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn gql_query_event(
        &mut self,
        editor: &Entity<EditorState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let value = editor.read(cx).value().to_string();
        if let Some((query, _)) = self.graphql_mut()
            && *query != value
        {
            *query = value;
            self.gql_edited(window, cx);
        }
    }

    pub(crate) fn gql_variables_event(
        &mut self,
        editor: &Entity<EditorState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let value = editor.read(cx).value().to_string();
        if let Some((_, variables)) = self.graphql_mut()
            && *variables != value
        {
            *variables = value;
            self.gql_edited(window, cx);
        }
    }

    pub(crate) fn gql_filter_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.wb.explorer.filter = input.read(cx).value().to_string();
            cx.notify();
        }
    }

    /// Typed into the variables form's field for `path`.
    fn var_typed(&mut self, path: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, _)) = self.gql.vars.get(path) else {
            return;
        };
        let typed = field.read(cx).value().to_string();
        let schema = self
            .wb
            .explorer
            .schema
            .as_ref()
            .and_then(|s| s.as_ref().ok());
        let Some(Body::GraphQL { query, variables }) =
            self.wb.open.as_mut().map(|o| &mut o.draft.body)
        else {
            return;
        };
        let lines = form_lines(query, variables, schema).unwrap_or_default();
        let Some(line) = lines.into_iter().find(|l| l.path == path) else {
            return;
        };
        let input = line.input(schema);
        if input.shown(line.raw.as_deref().unwrap_or_default()) == typed {
            return;
        }
        let value = line.stored(&input, &typed);
        if let Some(text) = graphql::set_member(variables, path, value) {
            *variables = text;
        }
        self.gql_edited(window, cx);
    }

    /// Sets (or with None leaves out) the variable or field at `path`.
    pub fn set_var(
        &mut self,
        path: &[String],
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, variables)) = self.graphql_mut()
            && let Some(text) = graphql::set_member(variables, path, value)
        {
            *variables = text;
        }
        self.gql_edited(window, cx);
    }

    pub fn pick_operation(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.wb.open {
            open.draft.operation = name;
        }
        self.gql_edited(window, cx);
    }

    fn beautify_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((query, _)) = self.graphql_mut()
            && let Some(laid_out) = graphql::pretty(query)
        {
            *query = laid_out;
        }
        self.gql_edited(window, cx);
    }

    pub fn fetch_schema(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.fetch_schema(&self.repaint.clone());
        self.gql_edited(window, cx);
    }

    /// A field clicked in the explorer joins the query where its path is, so one query
    /// can ask for several; with Add off, a root field starts it over.
    pub fn insert_field(
        &mut self,
        op: Operation,
        path: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ex = &self.wb.explorer;
        let (Some(Ok(schema)), Some(open)) = (&ex.schema, &mut self.wb.open) else {
            return;
        };
        let Body::GraphQL { query, variables } = &mut open.draft.body else {
            return;
        };
        let picked = match path.len() == 1 && ex.replace {
            true => schema.operation(op, path),
            false => schema.add(op, path, query, variables),
        };
        if let Some((text, vars)) = picked {
            *variables = match ex.blank {
                true => vars,
                false => schema.fill_nulls(&text, &vars),
            };
            *query = text;
        }
        self.gql_edited(window, cx);
    }

    fn toggle_type(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.gql.toggled.remove(&id) {
            self.gql.toggled.insert(id);
        }
        cx.notify();
    }

    /// Puts the open draft's query and variables into the GraphQL fields.
    pub(crate) fn sync_graphql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Body::GraphQL { query, variables }) = self.wb.open.as_ref().map(|o| &o.draft.body)
        else {
            self.gql.vars.clear();
            return;
        };
        let (query, variables) = (query.clone(), variables.clone());
        let g = &self.gql;
        for (editor, text) in [(&g.query, &query), (&g.variables, &variables)] {
            if editor.read(cx).value().as_ref() != text.as_str() {
                let text = text.clone();
                editor.update(cx, |e, cx| e.set_value(text, window, cx));
            }
        }
        if g.filter.read(cx).value().as_ref() != self.wb.explorer.filter {
            let text = self.wb.explorer.filter.clone();
            g.filter.update(cx, |f, cx| f.set_value(text, window, cx));
        }
        let schema = self
            .wb
            .explorer
            .schema
            .as_ref()
            .and_then(|s| s.as_ref().ok());
        let lines = form_lines(&query, &variables, schema).unwrap_or_default();
        let mut typed = HashSet::new();
        for line in &lines {
            let input = line.input(schema);
            let picked = matches!(input, Input::Boolean | Input::Choice(_));
            if line.fields || line.ticked == Some(false) || picked {
                continue;
            }
            typed.insert(line.path.clone());
            let shown = input.shown(line.raw.as_deref().unwrap_or_default());
            let field = match self.gql.vars.get(&line.path) {
                Some((field, _)) => field.clone(),
                None => {
                    let hint =
                        (line.default.as_ref()).map_or(String::new(), |d| tf("{} (default)", &[d]));
                    let field = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
                    let path = line.path.clone();
                    let sub = cx.subscribe_in(&field, window, move |this, _, event, window, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.var_typed(&path, window, cx);
                        }
                    });
                    self.gql
                        .vars
                        .insert(line.path.clone(), (field.clone(), sub));
                    field
                }
            };
            if field.read(cx).value().as_ref() != shown {
                field.update(cx, |f, cx| f.set_value(shown, window, cx));
            }
        }
        self.gql.vars.retain(|path, _| typed.contains(path));
    }

    fn muted(&self, text: impl Into<SharedString>, cx: &App) -> AnyElement {
        said(text.into(), cx.theme().muted_foreground)
    }

    fn variables_form(&self, query: &str, variables: &str, cx: &mut Context<Self>) -> Div {
        let ex = &self.wb.explorer;
        let schema = ex.schema.as_ref().and_then(|s| s.as_ref().ok());
        let random = !ex.blank;
        let Some(lines) = form_lines(query, variables, schema) else {
            let why = t("These variables aren't a JSON object: fix them under JSON.");
            return div().child(said(why.into(), theme::color(ORANGE)));
        };
        if lines.is_empty() {
            return div().child(self.muted(
                t("The query declares no variables. Declare them as in query Users($first: Int), or click a field with arguments in the schema."),
                cx,
            ));
        }
        let rows = lines
            .iter()
            .map(|line| self.var_row(line, schema, random, cx));
        div().flex().flex_col().gap_1().children(rows)
    }

    fn var_row(
        &self,
        line: &VarLine,
        schema: Option<&Schema>,
        random: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = line.path.join(".");
        let id = |part: &str| SharedString::from(format!("gql-{part}:{key}"));
        let input = line.input(schema);
        let raw = line.raw.as_deref();
        let top = line.path.len() == 1;
        let missing = line.required && raw.is_none_or(|r| r == "null");
        let shown = input.shown(raw.unwrap_or_default());
        let invalid = !line.fields && raw.is_some_and(|r| !input.valid(r));
        // A list of inputs is typed as JSON, from its fields' sample.
        let fill = schema
            .filter(|s| line.known && !line.fields && shown.is_empty() && s.is_input(&line.ty));
        let sample = line.sample(schema, random).to_string();
        let path = line.path.clone();
        let color = match missing {
            true => theme::color(ORANGE),
            false => cx.theme().foreground,
        };
        let label = match line.ticked {
            Some(ticked) => {
                let (path, sample) = (path.clone(), sample.clone());
                Checkbox::new(id("tick"))
                    .checked(ticked)
                    .label(line_label(line))
                    .tooltip(match ticked {
                        true => t("Sent; untick to leave it out"),
                        false => t("Not sent; tick to add it"),
                    })
                    .on_click(cx.listener(move |this, on: &bool, window, cx| {
                        let value = on.then(|| sample.clone());
                        this.set_var(&path, value, window, cx)
                    }))
                    .into_any_element()
            }
            None => div()
                .id(id("label"))
                .test_support()
                .truncate()
                .text_color(color)
                .child(line_label(line))
                .when(missing, |d| {
                    d.tooltip(|window, cx| {
                        Tooltip::new(t("Required: the server refuses the query without it."))
                            .build(window, cx)
                    })
                })
                .into_any_element(),
        };
        let row = div().flex().items_center().gap_2().text_sm().child(
            div()
                .w(px(220.))
                .flex_none()
                .pl(px((line.path.len() - 1) as f32 * 18.))
                .font_family("monospace")
                .child(label),
        );
        if line.fields || line.ticked == Some(false) {
            // An input object's fields are the rows below it.
            if !(top && line.fields) {
                return row;
            }
            let (why, value) = match raw.is_none_or(|r| r == "null") {
                true => (t("Fill in its fields"), Some(sample)),
                false => (t("Leave it out"), None),
            };
            return row.child(
                Button::new(id("fill"))
                    .ghost()
                    .xsmall()
                    .label(why)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_var(&path, value.clone(), window, cx)
                    })),
            );
        }
        let options: Vec<String> = match &input {
            Input::Boolean => vec!["true".into(), "false".into()],
            Input::Choice(values) => values.clone(),
            _ => Vec::new(),
        };
        let value = match options.is_empty() {
            false => {
                let this = cx.entity().downgrade();
                let current: SharedString = match shown.is_empty() {
                    true => t("(not set)").into(),
                    false => shown.clone().into(),
                };
                let (path, shown) = (path.clone(), shown.clone());
                Button::new(id("choice"))
                    .outline()
                    .xsmall()
                    .dropdown_caret(true)
                    .label(current)
                    .dropdown_menu(move |mut menu, _, _| {
                        for value in std::iter::once(String::new()).chain(options.clone()) {
                            let text = match value.is_empty() {
                                true => t("(not set)").to_owned(),
                                false => value.clone(),
                            };
                            let (this, path) = (this.clone(), path.clone());
                            let item = PopupMenuItem::new(text).checked(shown == value).on_click(
                                move |_, window, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        let line = this.var_line(&path);
                                        let schema = (this.wb.explorer.schema.as_ref())
                                            .and_then(|s| s.as_ref().ok());
                                        let stored =
                                            line.and_then(|l| l.stored(&l.input(schema), &value));
                                        this.set_var(&path, stored, window, cx)
                                    });
                                },
                            );
                            menu = menu.item(item);
                        }
                        menu
                    })
                    .into_any_element()
            }
            true => match self.gql.vars.get(&line.path) {
                Some((field, _)) => TextInput::new(field).small().into_any_element(),
                None => div().into_any_element(),
            },
        };
        let why = match input {
            Input::Number { whole: true } => t("Not a whole number"),
            Input::Number { whole: false } => t("Not a number"),
            _ => t("Not valid JSON"),
        };
        row.child(div().flex_1().child(value))
            .when(invalid, |row| {
                row.child(
                    div()
                        .id(id("invalid"))
                        .test_support()
                        .text_color(theme::color(ORANGE))
                        .child(IconName::TriangleAlert)
                        .tooltip(move |window, cx| Tooltip::new(why).build(window, cx)),
                )
            })
            .when(fill.is_some(), |row| {
                let (path, sample) = (path.clone(), sample.clone());
                row.child(
                    Button::new(id("fill"))
                        .ghost()
                        .xsmall()
                        .label(t("Fill in its fields"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_var(&path, Some(sample.clone()), window, cx)
                        })),
                )
            })
            .when(!line.known, |row| {
                let path = path.clone();
                row.child(
                    Button::new(id("remove"))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip(t("Remove"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_var(&path, None, window, cx)
                        })),
                )
            })
    }

    fn var_line(&self, path: &[String]) -> Option<VarLine> {
        let schema = self
            .wb
            .explorer
            .schema
            .as_ref()
            .and_then(|s| s.as_ref().ok());
        let Some(Body::GraphQL { query, variables }) = self.wb.open.as_ref().map(|o| &o.draft.body)
        else {
            return None;
        };
        let lines = form_lines(query, variables, schema)?;
        lines.into_iter().find(|l| l.path == path)
    }

    /// Query and variables on the left, schema explorer on the right.
    pub(crate) fn graphql_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let Body::GraphQL { query, variables } = &open.draft.body else {
            return div().into_any_element();
        };
        div()
            .size_full()
            .flex()
            .gap_3()
            .child(div().flex_1().min_w_0().h_full().child(self.query_side(
                query,
                variables,
                &open.draft.operation,
                cx,
            )))
            .child(
                div()
                    .id("gql-schema")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(self.schema_side(cx)),
            )
            .into_any_element()
    }

    fn query_side(
        &self,
        query: &str,
        variables: &str,
        operation: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let ex = &self.wb.explorer;
        // A document of several operations runs only the named one, as in Insomnia.
        let picker = graphql::operation_name(query, operation).map(|shown| {
            let names = graphql::operation_names(query);
            let this = cx.entity().downgrade();
            let current = shown.clone();
            Button::new("gql-operation")
                .outline()
                .xsmall()
                .dropdown_caret(true)
                .label(shown)
                .tooltip(t("The operation to run"))
                .dropdown_menu(move |mut menu, _, _| {
                    for name in &names {
                        let (this, name) = (this.clone(), name.clone());
                        let item = PopupMenuItem::new(name.clone())
                            .checked(current == name)
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.pick_operation(name.clone(), window, cx)
                                });
                            });
                        menu = menu.item(item);
                    }
                    menu
                })
        });
        let beautify = (!query.trim().is_empty()).then(|| {
            Button::new("gql-beautify")
                .ghost()
                .xsmall()
                .label(t("Beautify"))
                .tooltip(t(
                    "One field per line. A query with # comments is left as it is.",
                ))
                .on_click(cx.listener(|this, _, window, cx| this.beautify_query(window, cx)))
        });
        // Checked as sent: `{{n}}` may stand unquoted for a number.
        let error = (!variables.trim().is_empty())
            .then(|| json_error(&graphql::without_variables(variables)))
            .flatten();
        let vars_json = ex.vars_json;
        let tab = |id: &'static str, label: &str, json: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label.to_owned())
                .selected(vars_json == json)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wb.explorer.vars_json = json;
                    cx.notify();
                }))
        };
        let variables_header = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .id("gql-variables-label")
                    .test_support()
                    .child(t("Variables")),
            )
            .child(
                div()
                    .flex()
                    .child(tab("gql-vars-form", t("Form"), false))
                    .child(tab("gql-vars-json", "JSON", true)),
            )
            .child(
                Checkbox::new("gql-fill")
                    .label(t("Fill in values"))
                    .checked(!ex.blank)
                    .tooltip(t(
                        "On: a variable or field added gets a random value of its type, as gRPC's Fill body does. Off: it starts empty.",
                    ))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.wb.explorer.blank = !*on;
                        this.wb.save_state();
                        cx.notify();
                    })),
            )
            .children(error.map(|e| {
                div()
                    .text_color(theme::color(ORANGE))
                    .child(tf("Not valid JSON: {}", &[&e]))
            }));
        let variables_body = match vars_json {
            true => Editor::new(&self.gql.variables).flex_1().into_any_element(),
            false => div()
                .id("gql-vars-scroll")
                .test_support()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.variables_form(query, variables, cx))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(t("Query"))
                    .children(picker)
                    .children(beautify),
            )
            .child(
                div().flex_1().min_h_0().child(
                    // The query scrolls on its own above a divider to drag, as in Postman: a
                    // long one used to push the variables out of sight.
                    v_resizable("gql-split")
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(60.)..Pixels::MAX)
                                .child(Editor::new(&self.gql.query).size_full()),
                        )
                        .child(
                            resizable_panel()
                                .size(px(200.))
                                .size_range(px(80.)..Pixels::MAX)
                                .child(
                                    div()
                                        .size_full()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .pt_1()
                                        .child(variables_header)
                                        .child(variables_body),
                                ),
                        ),
                ),
            )
    }

    fn schema_side(&self, cx: &mut Context<Self>) -> Div {
        let ex = &self.wb.explorer;
        let fetch = match ex.loading {
            true => div().child(IconName::LoaderCircle).into_any_element(),
            false => {
                let name = match ex.schema.is_some() {
                    true => t("Refresh"),
                    false => t("Fetch schema"),
                };
                Button::new("gql-fetch")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .label(name)
                    .tooltip(t("Introspect using this request's URL, headers and auth"))
                    .on_click(cx.listener(|this, _, window, cx| this.fetch_schema(window, cx)))
                    .into_any_element()
            }
        };
        let add = matches!(ex.schema, Some(Ok(_))).then(|| {
            Checkbox::new("gql-add")
                .label(t("Add to the query"))
                .checked(!ex.replace)
                .tooltip(t(
                    "On: a clicked field joins the query, so one query can ask for several. Off: a root field replaces the query.",
                ))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    this.wb.explorer.replace = !*on;
                    this.wb.save_state();
                    cx.notify();
                }))
        });
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t("Schema")))
            .child(fetch)
            .children(add);
        let col = div().flex().flex_col().gap_2().child(header);
        match &ex.schema {
            None => col.child(self.muted(
                t("Fetch the schema to browse its queries, mutations and subscriptions."),
                cx,
            )),
            Some(Err(e)) => col.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(e.clone()),
            ),
            Some(Ok(schema)) => col
                .child(self.muted(tf("from {}", &[&ex.url]), cx))
                .child(TextInput::new(&self.gql.filter).small())
                .children(self.schema_tree(schema, cx)),
        }
    }

    fn schema_tree(&self, schema: &Schema, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ex = &self.wb.explorer;
        let filter = ex.filter.to_lowercase();
        let hit = |name: &str| name.to_lowercase().contains(&filter);
        let mut out = Vec::new();
        for (title, op, fields) in [
            (t("Query"), Operation::Query, &schema.query),
            (t("Mutation"), Operation::Mutation, &schema.mutation),
            // Sent over a WebSocket once it's the query: `is_subscription`.
            (
                t("Subscription"),
                Operation::Subscription,
                &schema.subscription,
            ),
        ] {
            if fields.is_empty() {
                continue;
            }
            let key = format!("{op:?}");
            let open = !self.gql.toggled.contains(&key);
            out.push(self.section(&key, format!("{title} ({})", fields.len()), open, 0, cx));
            if !open {
                continue;
            }
            for f in fields.iter().filter(|f| hit(&f.name)) {
                let click = Some((op, vec![f.name.clone()]));
                self.schema_field(
                    &mut out,
                    schema,
                    f,
                    format!("{key}/{}", f.name),
                    1,
                    click,
                    cx,
                );
            }
        }
        let types: Vec<_> = (schema.listed())
            .filter(|(name, ty)| hit(name) || ty.fields.iter().any(|f| hit(&f.name)))
            .collect();
        if types.is_empty() {
            return out;
        }
        let open = self.gql.toggled.contains("types");
        out.push(self.section("types", tf("Types ({})", &[&types.len()]), open, 0, cx));
        if !open {
            return out;
        }
        for (name, ty) in types {
            // As SDL writes them.
            let kind = match ty.kind.as_str() {
                "INPUT_OBJECT" => "input",
                "ENUM" => "enum",
                "INTERFACE" => "interface",
                _ => "type",
            };
            let key = format!("type/{name}");
            let open = self.gql.toggled.contains(&key);
            out.push(self.section(&key, format!("{kind} {name}"), open, 1, cx));
            if open {
                for f in &ty.fields {
                    self.schema_field(
                        &mut out,
                        schema,
                        f,
                        format!("{key}/{}", f.name),
                        2,
                        None,
                        cx,
                    );
                }
            }
        }
        out
    }

    fn section(
        &self,
        key: &str,
        title: String,
        open: bool,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = key.to_owned();
        div()
            .id(SharedString::from(format!("gql-section:{key}")))
            .test_support()
            .flex()
            .items_center()
            .gap_1()
            .pl(px(depth as f32 * 16.))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .child(match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            })
            .child(title)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_type(id.clone(), cx)))
            .into_any_element()
    }

    /// One schema field; when its type has fields (or values) of its own, a ▸ opens them,
    /// as deep as wanted. With `click`, a click on it (or on a field under it) goes into
    /// the query.
    #[allow(clippy::too_many_arguments)]
    fn schema_field(
        &self,
        out: &mut Vec<AnyElement>,
        schema: &Schema,
        f: &Field,
        key: String,
        depth: usize,
        click: Option<(Operation, Vec<String>)>,
        cx: &mut Context<Self>,
    ) {
        let args: Vec<_> = f.args.iter().map(|(n, t)| format!("{n}: {t}")).collect();
        let args = match args.is_empty() {
            true => String::new(),
            false => format!("({})", args.join(", ")),
        };
        // An enum value has no type.
        let label = match f.ty.is_empty() {
            true => f.name.clone(),
            false => format!("{}{args}: {}", f.name, f.ty),
        };
        let mut hover = f.description.clone();
        if click.is_some() {
            if !hover.is_empty() {
                hover.push_str("\n\n");
            }
            let replace = self.wb.explorer.replace && depth == 1;
            hover.push_str(click_hint(replace));
        }
        let fields = schema.fields_of(&f.base);
        let open = fields.is_some() && self.gql.toggled.contains(&key);
        let toggle = match fields {
            Some(_) => {
                let id = key.clone();
                div()
                    .id(SharedString::from(format!("gql-open:{key}")))
                    .test_support()
                    .size(px(16.))
                    .flex_none()
                    .cursor_pointer()
                    .child(match open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_type(id.clone(), cx)))
                    .into_any_element()
            }
            // Where a ▸ would be, so the names line up.
            None => div().size(px(16.)).flex_none().into_any_element(),
        };
        let name = div()
            .id(SharedString::from(format!("gql-field:{key}")))
            .test_support()
            .font_family("monospace")
            .truncate()
            .child(label)
            .when(!hover.is_empty(), |d| {
                d.tooltip(move |window, cx| Tooltip::new(hover.clone()).build(window, cx))
            })
            .when_some(click.clone(), |d, (op, path)| {
                d.cursor_pointer()
                    .hover(|s| s.text_color(gpui_kit::hsla(0.58, 0.9, 0.5, 1.)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.insert_field(op, &path, window, cx)
                    }))
            });
        out.push(
            div()
                .flex()
                .items_center()
                .gap_1()
                .pl(px(depth as f32 * 16.))
                .text_sm()
                .child(toggle)
                .child(name)
                .into_any_element(),
        );
        let (true, Some(fields)) = (open, fields) else {
            return;
        };
        for sub in fields {
            // An enum's values aren't fields to select.
            let click = (click.clone())
                .filter(|_| !sub.ty.is_empty())
                .map(|(op, path)| (op, [path, vec![sub.name.clone()]].concat()));
            let key = format!("{key}/{}", sub.name);
            self.schema_field(out, schema, sub, key, depth + 1, click, cx);
        }
    }
}
