use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};

use apitool_core::http;
use apitool_core::i18n::{t, tf};
use apitool_core::model::{Body, KeyValue};
use apitool_core::uploads;
use apitool_core::workbench::body::{
    BINARY_KINDS, BODY_KINDS, MAX_EDIT, RAW_TYPES, binary_kind, binary_switched, body_kind,
    file_summary, json_error, raw_type, set_raw_type, switch_body, too_big,
};
use apitool_core::workbench::palette::ORANGE;
use apitool_core::workbench::text::human_size;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kv::{KvEvent, KvTable};
use crate::theme;
use crate::window::ApiWindow;

/// The Body tab's fields, each holding its own copy of the draft's body.
pub struct BodyFields {
    /// A JSON or raw body's text.
    pub text: Entity<EditorState>,
    pub form: Entity<KvTable>,
    pub multipart: Entity<KvTable>,
    /// A binary body's file.
    pub path: Entity<InputState>,
    /// Bytes typed as Base64 or hex.
    pub bytes: Entity<TextareaState>,
    /// The types each request left, for coming back to.
    stash: HashMap<PathBuf, HashMap<usize, Body>>,
    language: &'static str,
    base64: Option<bool>,
}

impl BodyFields {
    pub fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> (Self, Vec<Subscription>) {
        let text = cx.new(|cx| EditorState::new(window, cx).line_number(true));
        let form = cx.new(|cx| KvTable::new("form", true, window, cx));
        let multipart = cx.new(|cx| KvTable::new("multipart", true, window, cx).files());
        let path = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("path/to/file (relative to the workspace)"))
        });
        let bytes = cx.new(|cx| TextareaState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&text, window, ApiWindow::body_text_event),
            cx.subscribe_in(&form, window, ApiWindow::form_event),
            cx.subscribe_in(&multipart, window, ApiWindow::multipart_event),
            cx.subscribe_in(&path, window, ApiWindow::body_path_event),
            cx.subscribe_in(&bytes, window, ApiWindow::body_bytes_event),
        ];
        let fields = Self {
            text,
            form,
            multipart,
            path,
            bytes,
            stash: HashMap::new(),
            language: "",
            base64: None,
        };
        (fields, subscriptions)
    }
}

/// `path` as typed in a body: relative to the workspace when inside it, so it still works
/// after a git clone.
pub fn shown_path(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    path.strip_prefix(&cwd)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Asks for files to send, as `shown_path`s; none when cancelled.
pub fn pick_paths(multiple: bool, cx: &mut App) -> impl Future<Output = Vec<String>> + use<> {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple,
        prompt: None,
    });
    async move {
        let paths = picked.await.ok().and_then(Result::ok).flatten();
        paths
            .unwrap_or_default()
            .iter()
            .map(|p| shown_path(p))
            .collect()
    }
}

/// A line of text, named by itself for screen readers (and tests).
pub fn said(text: SharedString, color: Hsla) -> AnyElement {
    div()
        .id(SharedString::from(format!("said:{text}")))
        .aria_label(text.clone())
        .w_full()
        .min_w_0()
        .text_sm()
        .text_color(color)
        .child(text)
        .test_support()
        .into_any_element()
}

fn said_strong(text: String, cx: &App) -> AnyElement {
    said(text.into(), cx.theme().foreground)
}

fn file_part(path: &str) -> KeyValue {
    let key = Path::new(path).file_stem().unwrap_or_default();
    KeyValue::new(key.to_string_lossy(), format!("@{path}"))
}

impl ApiWindow {
    fn body_mut(&mut self) -> Option<&mut Body> {
        self.wb.open.as_mut().map(|o| &mut o.draft.body)
    }

    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    pub fn pick_body_kind(&mut self, kind: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.wb.open else {
            return;
        };
        let stash = self.body.stash.entry(open.path.clone()).or_default();
        switch_body(&mut open.draft.body, kind, stash);
        self.edited(window, cx);
    }

    pub fn pick_raw_type(&mut self, mime: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.wb.open {
            set_raw_type(&mut open.draft.headers, mime);
        }
        self.edited(window, cx);
    }

    pub fn pick_binary_kind(&mut self, which: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(body) = self.body_mut()
            && binary_kind(body) != Some(which)
        {
            *body = binary_switched(body, which);
        }
        self.edited(window, cx);
    }

    /// Beautify (`pretty`) or Minify the JSON or XML body.
    fn reshape_body(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        let xml = (self.wb.open.as_ref()).is_some_and(|o| raw_type(&o.draft.headers) == "XML");
        if let Some(Body::Json { text } | Body::Text { text }) = self.body_mut() {
            let shaped = match (pretty, xml) {
                (true, true) => http::pretty_xml(text),
                (true, false) => http::pretty_json(text),
                (false, _) => http::minify_json(text),
            };
            if let Some(shaped) = shaped {
                *text = shaped;
            }
        }
        self.edited(window, cx);
    }

    /// Files chosen for the open request: they go with it without asking.
    fn picked(&self, files: &[String]) {
        if let Some(open) = &self.wb.open {
            for file in files {
                uploads::picked(&open.path, file);
                self.wb.ws.picked(file);
            }
        }
    }

    /// Files dropped on the Body tab: a binary body's file, or multipart parts.
    pub fn drop_files(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if self.wb.dialog.is_some() {
            return;
        }
        let paths: Vec<String> = paths.iter().map(|p| shown_path(p)).collect();
        self.picked(&paths);
        match self.body_mut() {
            Some(Body::File { path }) => {
                if let Some(last) = paths.last() {
                    *path = last.clone();
                }
            }
            Some(Body::Multipart { parts }) => parts.extend(paths.iter().map(|p| file_part(p))),
            _ => return,
        }
        self.edited(window, cx);
    }

    fn add_file_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = pick_paths(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            let paths = picked.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.picked(&paths);
                if let Some(Body::Multipart { parts }) = this.body_mut() {
                    parts.extend(paths.iter().map(|p| file_part(p)));
                }
                this.edited(window, cx);
            });
        })
        .detach();
    }

    fn browse_body_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = pick_paths(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(file) = picked.await.into_iter().next() {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.picked(std::slice::from_ref(&file));
                    if let Some(Body::File { path }) = this.body_mut() {
                        *path = file;
                    }
                    this.edited(window, cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn body_text_event(
        &mut self,
        editor: &Entity<EditorState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let value = editor.read(cx).value().to_string();
        let Some(open) = &mut self.wb.open else {
            return;
        };
        let json_only = matches!(open.draft.method.as_str(), "GRPC" | "SOCKETIO");
        match &mut open.draft.body {
            Body::Json { text } | Body::Text { text } => {
                // An editor not shown holds what was there before.
                if too_big(text).is_none() {
                    *text = value;
                }
            }
            // A body that can only be JSON: another type shows empty, and typing makes it JSON.
            body if json_only && !value.is_empty() => *body = Body::Json { text: value },
            _ => return,
        }
        cx.notify();
    }

    pub(crate) fn form_event(
        &mut self,
        table: &Entity<KvTable>,
        _: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = table.read(cx).rows(cx);
        if let Some(Body::Form { fields }) = self.body_mut() {
            *fields = rows;
        }
        cx.notify();
    }

    pub(crate) fn multipart_event(
        &mut self,
        table: &Entity<KvTable>,
        event: &KvEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let KvEvent::Picked(file) = event {
            self.picked(std::slice::from_ref(file));
        }
        let rows = table.read(cx).rows(cx);
        if let Some(Body::Multipart { parts }) = self.body_mut() {
            *parts = rows;
        }
        cx.notify();
    }

    pub(crate) fn body_path_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let value = input.read(cx).value().to_string();
        if let Some(Body::File { path }) = self.body_mut() {
            *path = value;
        }
        cx.notify();
    }

    pub(crate) fn body_bytes_event(
        &mut self,
        input: &Entity<TextareaState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let value = input.read(cx).value().to_string();
        if let Some(Body::Base64 { text } | Body::Hex { text }) = self.body_mut() {
            *text = value;
        }
        cx.notify();
    }

    /// Puts the open draft's body into the Body tab's fields.
    pub(crate) fn sync_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else {
            return;
        };
        let d = &open.draft;
        let empty = String::new();
        let text = match &d.body {
            Body::Json { text } | Body::Text { text } => text,
            _ => &empty,
        };
        let language = match &d.body {
            Body::Text { .. } => match raw_type(&d.headers) {
                "XML" | "HTML" => "html",
                "JavaScript" => "javascript",
                _ => "text",
            },
            _ => "json",
        };
        let f = &mut self.body;
        if too_big(text).is_none() && f.text.read(cx).value().as_ref() != text.as_str() {
            let text = text.clone();
            f.text.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        if f.language != language {
            f.language = language;
            f.text.update(cx, |e, cx| e.set_highlighter(language, cx));
        }
        let none = Vec::new();
        let fields = match &d.body {
            Body::Form { fields } => fields,
            _ => &none,
        };
        f.form.update(cx, |t, cx| t.set_rows(fields, window, cx));
        let parts = match &d.body {
            Body::Multipart { parts } => parts,
            _ => &none,
        };
        f.multipart
            .update(cx, |t, cx| t.set_rows(parts, window, cx));
        let (path, bytes) = match &d.body {
            Body::File { path } => (path, &empty),
            Body::Base64 { text } | Body::Hex { text } => (&empty, text),
            _ => (&empty, &empty),
        };
        if f.path.read(cx).value().as_ref() != path.as_str() {
            let value = path.clone();
            f.path.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        if f.bytes.read(cx).value().as_ref() != bytes.as_str() {
            let value = bytes.clone();
            f.bytes.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        let base64 = match &d.body {
            Body::Base64 { .. } => Some(true),
            Body::Hex { .. } => Some(false),
            _ => None,
        };
        if base64.is_some() && f.base64 != base64 {
            f.base64 = base64;
            let hint = match base64 {
                Some(true) => "SGVsbG8sIHdvcmxk",
                _ => "48 65 6c 6c 6f  or  0x48,0x65",
            };
            f.bytes
                .update(cx, |i, cx| i.set_placeholder(hint, window, cx));
        }
    }

    fn body_note(&self, text: impl Into<SharedString>, cx: &App) -> AnyElement {
        said(text.into(), cx.theme().muted_foreground)
    }

    fn warning(text: impl Into<SharedString>) -> AnyElement {
        said(text.into(), theme::color(ORANGE))
    }

    /// The text editor, or for text too big to edit, a note with its start and Clear.
    fn text_editor(&self, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some((said, start)) = too_big(text) else {
            return Editor::new(&self.body.text)
                .flex_1()
                .min_h(px(120.))
                .into_any_element();
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .child(said_strong(said, cx))
            .child(
                div()
                    .font_family("monospace")
                    .child(self.body_note(start, cx)),
            )
            .child(
                div().child(
                    Button::new("body-clear")
                        .ghost()
                        .small()
                        .label(t("Clear"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(Body::Json { text } | Body::Text { text }) = this.body_mut()
                            {
                                text.clear();
                            }
                            this.edited(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    /// Beautify, Minify, a hint while it isn't JSON, and the editor.
    fn json_editor(&self, text: &str, cx: &mut Context<Self>) -> Div {
        // Only a hint: `{{var}}` placeholders legitimately make the raw text invalid.
        let error = (!text.trim().is_empty() && text.len() <= MAX_EDIT)
            .then(|| json_error(text))
            .flatten();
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
                    .child(
                        Button::new("body-beautify")
                            .ghost()
                            .xsmall()
                            .label(t("Beautify"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reshape_body(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("body-minify")
                            .ghost()
                            .xsmall()
                            .label(t("Minify"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reshape_body(false, window, cx)
                            })),
                    )
                    .children(error.map(|e| {
                        let note = Self::warning(tf("Not valid JSON: {}", &[&e]));
                        div().min_w_0().truncate().child(note)
                    })),
            )
            .child(self.text_editor(text, cx))
    }

    fn raw_editor(&self, text: &str, cx: &mut Context<Self>) -> Div {
        let shown = (self.wb.open.as_ref()).map_or("Text", |o| raw_type(&o.draft.headers));
        let this = cx.entity().downgrade();
        let picker = Button::new("raw-type")
            .ghost()
            .xsmall()
            .dropdown_caret(true)
            .label(shown)
            .tooltip(t("Sets the Content-Type header"))
            .dropdown_menu(move |mut menu, _, _| {
                for (label, mime) in RAW_TYPES {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(shown == label).on_click(
                        move |_, window, cx| {
                            let _ =
                                this.update(cx, |this, cx| this.pick_raw_type(mime, window, cx));
                        },
                    ));
                }
                menu
            });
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
                    // The header's own name: what the picker changes, untranslated as in the
                    // table.
                    .child("Content-Type")
                    .child(picker)
                    .when(shown == "XML", |row| {
                        row.child(
                            Button::new("body-beautify")
                                .ghost()
                                .xsmall()
                                .label(t("Beautify"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.reshape_body(true, window, cx)
                                })),
                        )
                    }),
            )
            .child(self.text_editor(text, cx))
    }

    fn multipart_editor(&self, parts: &[KeyValue], cx: &mut Context<Self>) -> Div {
        let missing = (parts.iter().filter(|p| p.enabled))
            .filter_map(|p| p.value.strip_prefix('@'))
            .filter(|file| !file.contains("{{"))
            .filter_map(|file| uploads::look(file).err())
            .map(Self::warning);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.body_note(
                t("A value starting with @ uploads that file, e.g. @files/photo.png (relative to the workspace). Or drop files here. A file you didn't pick, from outside the workspace's files folder, is asked about before it's sent."),
                cx,
            ))
            .child(
                div().child(
                    Button::new("body-add-file")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .label(t("File…"))
                        .tooltip(t("Add a file part"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_file_part(window, cx)),
                        ),
                ),
            )
            .child(self.body.multipart.clone())
            .children(missing)
    }

    fn binary_editor(&self, body: &Body, cx: &mut Context<Self>) -> Div {
        let now = binary_kind(body);
        let kinds = BINARY_KINDS
            .into_iter()
            .enumerate()
            .map(|(which, label)| {
                Button::new(("binary-kind", which))
                    .ghost()
                    .xsmall()
                    .label(t(label))
                    .selected(now == Some(which))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_binary_kind(which, window, cx)
                    }))
            })
            .collect::<Vec<_>>();
        let col = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().gap_1().children(kinds));
        match body {
            Body::File { path } => {
                let summary = file_summary(path).map(|s| match s {
                    Ok(said) => self.body_note(said, cx),
                    Err(e) => Self::warning(e),
                });
                col.child(self.body_note(
                    t("The file's bytes are the body, as they are. Content-Type comes from the extension unless set under Headers. Or drop a file here. A file you didn't pick, from outside the workspace's files folder, is asked about before it's sent."),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.body.path).small()),
                        )
                        .child(
                            Button::new("body-browse")
                                .ghost()
                                .xsmall()
                                .icon(IconName::FolderOpen)
                                .tooltip(t("Choose a file"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.browse_body_file(window, cx)
                                })),
                        ),
                )
                .children(summary)
            }
            Body::Base64 { text } | Body::Hex { text } => {
                let said = match body.typed_bytes() {
                    _ if text.contains("{{") => Some(self.body_note(
                        t("Decoded when sent, once its variables are filled in."),
                        cx,
                    )),
                    Some(Ok(bytes)) => Some(self.body_note(
                        tf(
                            "{} as sent · application/octet-stream unless set under Headers",
                            &[&human_size(bytes.len())],
                        ),
                        cx,
                    )),
                    Some(Err(e)) => Some(Self::warning(e)),
                    None => None,
                };
                col.child(Textarea::new(&self.body.bytes).h(px(140.)))
                    .children(said)
            }
            _ => col,
        }
    }

    /// The Body tab: GraphQL's query, a JSON-only body (gRPC, Socket.IO), or a body type
    /// to pick and its editor.
    pub(crate) fn body_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let d = &open.draft;
        // GRAPHQL requests are always a query; no body type to pick.
        if d.method == "GRAPHQL" && matches!(d.body, Body::GraphQL { .. }) {
            return self.graphql_tab(cx);
        }
        let drop = cx.listener(|this, paths: &ExternalPaths, window, cx| {
            this.drop_files(paths.paths(), window, cx)
        });
        let root = div()
            .id("body-drop")
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_2()
            .on_drop(drop);
        if let "GRPC" | "SOCKETIO" = d.method.as_str() {
            let text = match &d.body {
                Body::Json { text } | Body::Text { text } => text.as_str(),
                _ => "",
            };
            let note = (d.method == "SOCKETIO").then(|| {
                self.body_note(
                    match d.effective_settings().sio_v2 {
                        true => t("v2 has no auth payload: a JSON body isn't sent. Put what the server checks in Params; they go on the handshake's query."),
                        false => t("A JSON body is sent as the auth payload when joining the namespace."),
                    },
                    cx,
                )
            });
            return root
                .child(self.json_editor(text, cx))
                .children(note)
                .into_any_element();
        }
        let now = body_kind(&d.body);
        let kinds = BODY_KINDS
            .into_iter()
            .enumerate()
            .map(|(i, (label, mime))| {
                Button::new(("body-kind", i))
                    .ghost()
                    .xsmall()
                    .label(t(label))
                    .selected(i == now)
                    .when(!mime.is_empty(), |b| b.tooltip(mime))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.pick_body_kind(i, window, cx)),
                    )
            })
            .collect::<Vec<_>>();
        let editor = match &d.body {
            Body::None => div().child(self.body_note(t("This request has no body."), cx)),
            Body::Json { text } => self.json_editor(text, cx),
            Body::Text { text } => self.raw_editor(text, cx),
            Body::Form { .. } => div().child(self.body.form.clone()),
            Body::Multipart { parts } => self.multipart_editor(parts, cx),
            body @ (Body::File { .. } | Body::Base64 { .. } | Body::Hex { .. }) => {
                self.binary_editor(body, cx)
            }
            Body::GraphQL { .. } => div(),
        };
        let kinds = div().flex().flex_none().gap_1().children(kinds);
        // Rows scroll under the type; a text scrolls in its own editor.
        let editor = match &d.body {
            Body::Form { .. } | Body::Multipart { .. } => div()
                .id(("body-rows", now))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(editor)
                .test_support()
                .into_any_element(),
            _ => div()
                .flex_1()
                .flex()
                .flex_col()
                .child(editor)
                .into_any_element(),
        };
        root.child(kinds).child(editor).into_any_element()
    }
}
