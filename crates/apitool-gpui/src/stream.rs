use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use apitool_core::http::{minify_json, pretty_json};
use apitool_core::i18n::{t, tf};
use apitool_core::model::{NatsSend, Request};
use apitool_core::stream::event_with;
use apitool_core::workbench::editor::{composes, streams};
use apitool_core::workbench::palette::{ORANGE, event_badge};
use apitool_core::workbench::text::{UTC_OFFSET, clock, human_size, pretty_event};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kv::KvTable;
use crate::response::{named, steady};
use crate::theme;
use crate::window::{ApiWindow, Bench};

/// Where a field's text lives in the workbench; None while there's nowhere to put it.
pub(crate) type Slot = Rc<dyn Fn(&mut Bench) -> Option<&mut String>>;

pub(crate) fn slot(f: impl Fn(&mut Bench) -> Option<&mut String> + 'static) -> Slot {
    Rc::new(f)
}

pub(crate) fn draft(wb: &mut Bench) -> Option<&mut Request> {
    wb.open.as_mut().map(|o| &mut o.draft)
}

/// Puts a picked QoS into the draft.
pub(crate) type SetQos = Rc<dyn Fn(&mut Request, u8)>;

/// What's done when a field is left or Enter is pressed in it.
pub(crate) type Done = fn(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>);

/// A single-line field showing, and writing, the text at its slot.
pub(crate) struct Field {
    pub input: Entity<InputState>,
    slot: Slot,
    _subscription: Subscription,
}

impl Field {
    pub(crate) fn new(
        placeholder: &str,
        slot: Slot,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<ApiWindow>,
    ) -> Self {
        let placeholder = placeholder.to_owned();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let at = slot.clone();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    if let Some(text) = at(&mut this.wb) {
                        *text = value;
                    }
                    this.sync_hints(window, cx);
                    cx.notify();
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    if let Some(done) = done {
                        done(this, window, cx);
                    }
                }
                _ => {}
            },
        );
        Self {
            input,
            slot,
            _subscription: subscription,
        }
    }

    pub(crate) fn sync(&self, wb: &mut Bench, window: &mut Window, cx: &mut App) {
        let Some(text) = (self.slot)(wb) else { return };
        if self.input.read(cx).value().as_ref() != text.as_str() {
            let text = text.clone();
            self.input.update(cx, |i, cx| i.set_value(text, window, cx));
        }
    }
}

/// The GPUI-only state of stream requests: the composer, the log's filter, and the fields
/// of the Topics, Subjects, Key-value and Properties tabs and of the gRPC bar.
pub struct StreamUi {
    pub compose: Entity<TextareaState>,
    /// The lines `compose` was last given.
    compose_rows: usize,
    pub event: Field,
    pub filter: Field,
    pub mqtt_topic: Field,
    pub nats_subject: Field,
    pub nats_reply: Field,
    pub bucket: Field,
    pub key: Field,
    pub value: Field,
    pub content_type: Field,
    pub response_topic: Field,
    pub expiry: Entity<InputState>,
    pub proto: Field,
    pub properties: Entity<KvTable>,
    /// One filter per topic row.
    pub topics: Vec<Field>,
    /// Subject, stream and queue group per subject row.
    pub subjects: Vec<[Field; 3]>,
    log: UniformListScrollHandle,
    /// Rows the log had when last drawn, to follow new ones at the bottom.
    rows: usize,
    /// A once-a-second redraw is running for the connection's clock.
    ticking: bool,
    /// The method and encoding the placeholders were set for.
    pub(crate) hinted: Option<(String, usize)>,
    _subscriptions: Vec<Subscription>,
}

fn compose_hint(method: &str, encoding: usize, named: bool) -> &'static str {
    match (method, encoding) {
        ("GRPC", _) => t("Message (JSON)"),
        ("SOCKETIO", _) if named => t("Its argument: JSON, or text"),
        ("SOCKETIO", _) => t("An event and its argument: chat {\"text\": \"hi\"}"),
        ("WS", 1) => "SGVsbG8sIHdvcmxk",
        ("WS", 2) => "48 65 6c 6c 6f",
        _ => t("Message"),
    }
}

fn url_hint(method: &str) -> &'static str {
    match method {
        "MQTT" => "mqtt://{{broker}}:1883",
        "NATS" => "nats://{{server}}:4222",
        "SOCKETIO" => "http://{{host}}:3000/namespace",
        "WS" => "wss://{{host}}/socket",
        "GRPC" => "http://{{host}}:50051",
        _ => "https://{{host}}/path",
    }
}

impl StreamUi {
    pub fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let compose = cx.new(|cx| TextareaState::new(window, cx).rows(4));
        let field = |hint: &str, slot: Slot, window: &mut Window, cx: &mut Context<ApiWindow>| {
            Field::new(hint, slot, None, window, cx)
        };
        let event = field(
            t("chat; empty: the message names it"),
            slot(|wb| Some(&mut wb.compose.event)),
            window,
            cx,
        );
        let filter = field(
            t("Filter messages"),
            slot(|wb| {
                let path = wb.open.as_ref()?.path.clone();
                (wb.stream.as_mut())
                    .filter(|s| s.path == path)
                    .map(|s| &mut s.filter.text)
            }),
            window,
            cx,
        );
        let mqtt_topic = field(
            "devices/42/cmd",
            slot(|wb| Some(&mut draft(wb)?.mqtt.topic)),
            window,
            cx,
        );
        let nats_subject = field(
            "orders.new",
            slot(|wb| Some(&mut draft(wb)?.nats.subject)),
            window,
            cx,
        );
        let nats_reply = field(
            t("Reply subject (optional)"),
            slot(|wb| Some(&mut draft(wb)?.nats.reply)),
            window,
            cx,
        );
        let bucket = field(
            "config",
            slot(|wb| Some(&mut draft(wb)?.nats.bucket)),
            window,
            cx,
        );
        let key = field(
            "feature.dark-mode",
            slot(|wb| Some(&mut draft(wb)?.nats.key)),
            window,
            cx,
        );
        let value = field("", slot(|wb| Some(&mut draft(wb)?.nats.value)), window, cx);
        let content_type = field(
            "application/json",
            slot(|wb| Some(&mut draft(wb)?.mqtt.content_type)),
            window,
            cx,
        );
        let response_topic = field(
            "replies/42",
            slot(|wb| Some(&mut draft(wb)?.mqtt.response_topic)),
            window,
            cx,
        );
        let proto = field(
            "protos/service.proto",
            slot(|wb| Some(&mut draft(wb)?.proto)),
            window,
            cx,
        );
        let expiry = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        let properties = cx.new(|cx| KvTable::new("mqtt-properties", true, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&compose, window, |this, compose, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.wb.compose.text = compose.read(cx).value().to_string();
                    this.wb.compose.error.clear();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&expiry, window, |this, expiry, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let secs = expiry.read(cx).value().trim().parse().unwrap_or(0);
                    if let Some(d) = draft(&mut this.wb) {
                        d.mqtt.expiry_secs = secs;
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&properties, window, |this, table, _, _, cx| {
                let rows = table.read(cx).rows(cx);
                if let Some(d) = draft(&mut this.wb) {
                    d.mqtt.user_properties = rows;
                }
                cx.notify();
            }),
        ];
        Self {
            compose,
            compose_rows: 4,
            event,
            filter,
            mqtt_topic,
            nats_subject,
            nats_reply,
            bucket,
            key,
            value,
            content_type,
            response_topic,
            expiry,
            proto,
            properties,
            topics: Vec::new(),
            subjects: Vec::new(),
            log: UniformListScrollHandle::new(),
            rows: 0,
            ticking: false,
            hinted: None,
            _subscriptions: subscriptions,
        }
    }

    fn fields(&self) -> [&Field; 11] {
        [
            &self.event,
            &self.filter,
            &self.mqtt_topic,
            &self.nats_subject,
            &self.nats_reply,
            &self.bucket,
            &self.key,
            &self.value,
            &self.content_type,
            &self.response_topic,
            &self.proto,
        ]
    }
}

impl ApiWindow {
    /// The open request connects instead of sending.
    pub(crate) fn streaming(&self) -> bool {
        (self.wb.open.as_ref()).is_some_and(|o| streams(&o.draft, &self.wb.grpc_methods))
    }

    /// The least height of the stream's pane: one written to keeps its message box and
    /// a few lines of its log, or of the message opened from it.
    pub(crate) fn stream_least(&self) -> f32 {
        match (self.wb.open.as_ref()).is_some_and(|o| composes(&o.draft, &self.wb.grpc_methods)) {
            true => 250.,
            false => 120.,
        }
    }

    /// The open gRPC request's methods, read again when their source changes.
    pub(crate) fn refresh_rpcs(&mut self) {
        let Some(source) = self.grpc_source() else {
            return;
        };
        if (self.wb.grpc_methods.as_ref()).is_none_or(|(p, _)| *p != source) {
            let methods = apitool_core::grpc::methods(&source);
            self.wb.grpc_methods = Some((source, methods));
        }
    }

    pub(crate) fn grpc_source(&self) -> Option<String> {
        let open = self.wb.open.as_ref().filter(|o| o.draft.method == "GRPC")?;
        let d = &open.draft;
        let url = d.resolved(&self.wb.all_vars()).0.url;
        Some(apitool_core::grpc::source(
            &d.proto,
            &url,
            &d.settings.import_paths,
        ))
    }

    /// Puts what the workbench holds into the stream fields that keep their own copy.
    pub(crate) fn sync_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.streams;
        for field in ui.fields() {
            field.sync(&mut self.wb, window, cx);
        }
        let text = self.wb.compose.text.clone();
        // Two lines while a message of the log is open: the room is the message's.
        let reading = (self.wb.stream.as_ref()).is_some_and(|s| s.selected.is_some());
        let lines = if reading { 2 } else { 4 };
        if std::mem::replace(&mut ui.compose_rows, lines) != lines {
            ui.compose.update(cx, |c, cx| c.set_rows(lines, cx));
        }
        if ui.compose.read(cx).value().as_ref() != text {
            ui.compose.update(cx, |c, cx| c.set_value(text, window, cx));
        }
        let Some(d) = self.wb.open.as_ref().map(|o| &o.draft) else {
            return;
        };
        let shown = ui.expiry.read(cx).value().trim().parse().unwrap_or(0);
        if shown != d.mqtt.expiry_secs {
            let secs = d.mqtt.expiry_secs.to_string();
            ui.expiry.update(cx, |e, cx| e.set_value(secs, window, cx));
        }
        let rows = &d.mqtt.user_properties;
        ui.properties
            .update(cx, |t, cx| t.set_rows(rows, window, cx));
        let counts = (d.mqtt.topics.len(), d.nats.subjects.len());
        self.sync_hints(window, cx);
        self.sync_rows(counts, window, cx);
    }

    /// The placeholders of the URL and the box, for the kind of request and what it sends.
    fn sync_hints(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.wb.open.as_ref().map(|o| &o.draft) else {
            return;
        };
        let c = &self.wb.compose;
        let named = d.method == "SOCKETIO" && !c.event.trim().is_empty();
        let hinted = (format!("{}{named}", d.method), c.encoding);
        if self.streams.hinted.as_ref() == Some(&hinted) {
            return;
        }
        let hint = compose_hint(&d.method, c.encoding, named);
        (self.streams.compose).update(cx, |c, cx| c.set_placeholder(hint, window, cx));
        let hint = url_hint(&d.method);
        (self.url).update(cx, |u, cx| u.set_placeholder(hint, window, cx));
        self.streams.hinted = Some(hinted);
    }

    /// Cmd+Enter: on a live connection, sends the box; otherwise sends the request.
    pub(crate) fn send_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.wb.stream.as_ref().is_some_and(|s| s.live) {
            true => self.send_message(cx),
            false => self.send(window, cx),
        }
    }

    pub fn send_message(&mut self, cx: &mut Context<Self>) {
        let vars = self.wb.all_vars();
        let Some(s) = self.wb.stream.as_ref() else {
            return;
        };
        let draft = self.wb.open.as_ref().map(|o| &o.draft);
        let sent = s.send_compose(&self.wb.compose, draft, &vars);
        self.wb.compose.error = sent.err().unwrap_or_default();
        cx.notify();
    }

    fn pick_event(&mut self, n: u64, cx: &mut Context<Self>) {
        let Some(s) = &mut self.wb.stream else { return };
        if s.selected.as_ref().is_some_and(|(at, _)| *at == n) {
            s.selected = None;
        } else {
            let log = s.log.lock().unwrap();
            let text = (n.checked_sub(log.dropped))
                .and_then(|i| log.events.get(i as usize))
                .map(|(_, e)| pretty_event(event_badge(e).2));
            drop(log);
            s.selected = text.map(|text| (n, text));
        }
        cx.notify();
    }

    fn save_message(&mut self, cx: &mut Context<Self>) {
        let whole = self.composed_whole();
        if let Some(d) = draft(&mut self.wb)
            && !whole.trim().is_empty()
            && !d.messages.contains(&whole)
        {
            d.messages.push(whole);
        }
        cx.notify();
    }

    /// The box as saved: with a Socket.IO event named, the name and its argument.
    fn composed_whole(&self) -> String {
        let c = &self.wb.compose;
        let socketio = (self.wb.open.as_ref()).is_some_and(|o| o.draft.method == "SOCKETIO");
        match socketio && !c.event.trim().is_empty() {
            true => event_with(c.event.trim(), &c.text),
            false => c.text.clone(),
        }
    }

    fn pick_saved(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(message) = (self.wb.open.as_ref()).and_then(|o| o.draft.messages.get(ix).cloned())
        else {
            return;
        };
        let socketio = (self.wb.open.as_ref()).is_some_and(|o| o.draft.method == "SOCKETIO");
        let named = socketio && !self.wb.compose.event.trim().is_empty();
        if named && message == self.composed_whole() {
            return;
        }
        if named {
            self.wb.compose.event.clear();
        }
        self.wb.compose.text = message;
        self.sync(window, cx);
        cx.notify();
    }

    fn remove_saved(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(d) = draft(&mut self.wb)
            && ix < d.messages.len()
        {
            d.messages.remove(ix);
        }
        cx.notify();
    }

    fn reformat(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = &self.wb.compose.text;
        let done = match pretty {
            true => pretty_json(text),
            false => minify_json(text),
        };
        if let Some(done) = done {
            self.wb.compose.text = done;
            self.sync(window, cx);
        }
        cx.notify();
    }

    /// Redraws once a second while connected, for the connection's clock.
    fn tick_live(&mut self, cx: &mut Context<Self>) {
        if self.streams.ticking {
            return;
        }
        self.streams.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let live = this.update(cx, |this, cx| {
                    cx.notify();
                    let live = this.wb.stream.as_ref().is_some_and(|s| s.live);
                    this.streams.ticking = live;
                    live
                });
                if !matches!(live, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The response area of a stream request: its log, and the box its messages are typed
    /// in; before Connect, what Connect does.
    pub(crate) fn stream_pane(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let sends = composes(&open.draft, &self.wb.grpc_methods);
        let path = open.path.clone();
        let muted = cx.theme().muted_foreground;
        let has_session = self.wb.stream.as_ref().is_some_and(|s| s.path == path);
        if !has_session {
            let note = match open.draft.method.as_str() {
                "MQTT" => t(
                    "Press Connect to reach the broker; it subscribes to the topics in the Topics tab. Scripts don't run for MQTT.",
                ),
                "NATS" => t(
                    "Press Connect to reach the server; it subscribes to the subjects in the Subjects tab. Scripts don't run for NATS.",
                ),
                "GRPC" => t(
                    "Press Connect to start the call. The body is the first message (for a client stream, an array is several, empty is none). Scripts don't run for streams.",
                ),
                "SOCKETIO" => t(
                    "Press Connect to join the namespace, then send events: a name, then its argument. Scripts don't run for Socket.IO.",
                ),
                "GRAPHQL" => t(
                    "A subscription: press Connect to start it; each event shows here. Scripts don't run for subscriptions.",
                ),
                _ => t("Press Connect to open the stream. Scripts don't run for WebSocket/SSE."),
            };
            return div()
                .id("stream-pane")
                .size_full()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .child(
                    div()
                        .id("stream-note")
                        .text_sm()
                        .text_color(muted)
                        .child(note)
                        .test_support(),
                )
                .when(sends, |pane| pane.child(self.composer(false, cx)))
                .into_any_element();
        }
        let Some(s) = self.wb.stream.as_mut() else {
            return div().into_any_element();
        };
        let (total, shown) = {
            let log = s.log.lock().unwrap();
            s.filter.update(&log);
            let at = |n: u64| n.checked_sub(log.dropped).map(|i| i as usize);
            let selected = s.selected.as_ref().map(|(n, _)| *n);
            if selected.and_then(at).is_none_or(|i| i >= log.events.len()) {
                s.selected = None;
            }
            (log.events.len(), s.filter.hits.len())
        };
        let live = s.live;
        let can_send = s.outgoing.is_some();
        let filtered = s.filter.active();
        let received = s.filter.received;
        let hits: Option<Vec<u64>> = filtered.then(|| s.filter.hits.iter().copied().collect());
        let count = hits.as_ref().map_or(total, Vec::len);
        let log = s.log.clone();
        let opened = s.opened;
        let selected = s.selected.clone();
        let secs = format!("{:.0}", s.started.elapsed().as_secs_f32());
        if count > self.streams.rows && self.streams.log.is_scrolled_to_end() != Some(false) {
            self.streams.log.scroll_to_bottom();
        }
        self.streams.rows = count;
        if live {
            self.tick_live(cx);
        }

        let state = match live {
            true => div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().size(px(8.)).rounded_full().bg(cx.theme().success))
                .child(
                    steady(&[&tf("Connected {} s", &[&"0000"])])
                        .child(tf("Connected {} s", &[&secs])),
                ),
            false => div().text_color(muted).child(t("Not connected").to_owned()),
        };
        let counted = match filtered {
            true => tf("{} of {} events", &[&shown, &total]),
            false => tf("{} events", &[&total]),
        };
        let direction = |id: &'static str, dir: bool, icon: IconName, label: &'static str| {
            let on = received == Some(dir);
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .selected(on)
                .toggled(on)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = &mut this.wb.stream {
                        s.filter.received = (!on).then_some(dir);
                    }
                    cx.notify();
                }))
        };
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(state)
            .child(
                named("stream-count", counted)
                    .flex_1()
                    .min_w(px(86.))
                    .truncate()
                    .text_color(muted),
            )
            .child(
                Button::new("stream-clear")
                    .ghost()
                    .xsmall()
                    .label(t("Clear"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(s) = &mut this.wb.stream {
                            s.log.lock().unwrap().clear();
                            s.selected = None;
                        }
                        cx.notify();
                    })),
            )
            .child(direction(
                "sent-only",
                false,
                IconName::ArrowUp,
                t("Sent only"),
            ))
            .child(direction(
                "received-only",
                true,
                IconName::ArrowDown,
                t("Received only"),
            ))
            .child(
                div()
                    .w(px(160.))
                    .min_w(px(90.))
                    .child(Input::new(&self.streams.filter.input).small()),
            );

        let this = cx.entity().downgrade();
        let picked = selected.as_ref().map(|(n, _)| *n);
        let mono = cx.theme().mono_font_family.clone();
        let even_digits = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
        let list = uniform_list("stream-log", count, move |range, _, cx| {
            let log = log.lock().unwrap();
            let muted = cx.theme().muted_foreground;
            let highlight = cx.theme().selection;
            range
                .filter_map(|row| {
                    let i = match &hits {
                        Some(hits) => hits.get(row)?.checked_sub(log.dropped)? as usize,
                        None => row,
                    };
                    let (at, event) = log.events.get(i)?;
                    let n = log.dropped + i as u64;
                    let (badge, rgb, text) = event_badge(event);
                    let line: String = text
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(300)
                        .collect();
                    let this = this.clone();
                    let since = format!("{:.3}", at.as_secs_f32());
                    Some(
                        div()
                            .id(("stream-row", n as usize))
                            .tooltip(|window, cx| {
                                Tooltip::new(t("Click to see it whole")).build(window, cx)
                            })
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .text_sm()
                            .cursor_pointer()
                            .when(picked == Some(n), |row| row.bg(highlight))
                            .child(
                                div()
                                    .id(("stream-at", n as usize))
                                    .flex_none()
                                    .font_features(even_digits.clone())
                                    .text_color(muted)
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tf("+{} s after connecting", &[&since]))
                                            .build(window, cx)
                                    })
                                    .child(clock(opened + *at, *UTC_OFFSET)),
                            )
                            .child(
                                div()
                                    .w(px(56.))
                                    .flex_none()
                                    .font_family(mono.clone())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb.map_or(muted, theme::color))
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .child(line),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| this.pick_event(n, cx));
                            })
                            .test_support(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.streams.log)
        .flex_1()
        // With room for one of them only, the message opened has it: it's what was asked for.
        .min_h(px(if selected.is_some() { 0. } else { 60. }));

        let reading = selected.is_some();
        let detail = selected.map(|(_, text)| {
            let copied = text.clone();
            div()
                .flex_basis(px(160.))
                .flex_shrink(1.)
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .text_sm()
                        .child(
                            Button::new("stream-copy")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(t("Copy"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                                }),
                        )
                        .child(div().text_color(muted).child(human_size(text.len())))
                        .child(div().flex_1())
                        .child(
                            Button::new("stream-detail-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip(t("Close"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(s) = &mut this.wb.stream {
                                        s.selected = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("stream-detail")
                        .flex_1()
                        .overflow_y_scroll()
                        .text_sm()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(text)
                        .test_support(),
                )
        });

        div()
            .id("stream-pane")
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(if reading { 4. } else { 8. }))
            .p_3()
            .child(bar)
            .when(sends, |pane| pane.child(self.composer(can_send, cx)))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(list)
            .children(detail)
            .into_any_element()
    }

    /// The box a stream's messages are typed in, with what the kind of request sends
    /// beside it; there before Connect and after the connection ends, Send greyed.
    fn composer(&self, can_send: bool, cx: &mut Context<Self>) -> Div {
        let Some(open) = &self.wb.open else {
            return div();
        };
        let d = &open.draft;
        let c = &self.wb.compose;
        let ui = &self.streams;
        let label = |text: &str| div().text_sm().child(text.to_owned());
        let mut col = div().flex().flex_col().gap_2();
        if d.method == "NATS" {
            let names = |s: NatsSend| match s {
                NatsSend::Publish => (
                    t("Publish"),
                    t("Sends it; nothing says whether anyone got it"),
                ),
                NatsSend::Request => (
                    t("Request"),
                    t("Request waits for the first reply, on an inbox of its own"),
                ),
                NatsSend::JetStream => (
                    t("JetStream publish"),
                    t("Waits for a stream to store it, and says which and where"),
                ),
            };
            let current = d.nats.send;
            let this = cx.entity().downgrade();
            let picker = Button::new("nats-send")
                .outline()
                .small()
                .label(names(current).0)
                .tooltip(names(current).1)
                .dropdown_caret(true)
                .dropdown_menu(move |mut menu, _, _| {
                    for s in [NatsSend::Publish, NatsSend::Request, NatsSend::JetStream] {
                        let this = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(names(s).0)
                                .checked(current == s)
                                .on_click(move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        if let Some(d) = draft(&mut this.wb) {
                                            d.nats.send = s;
                                        }
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                });
            col = col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(label(t("Publish to")))
                    .child(
                        div()
                            .w(px(240.))
                            .child(Input::new(&ui.nats_subject.input).small()),
                    )
                    .child(picker)
                    .when(current == NatsSend::Publish, |row| {
                        row.child(
                            div()
                                .w(px(200.))
                                .child(Input::new(&ui.nats_reply.input).small()),
                        )
                    }),
            );
        }
        if d.method == "MQTT" {
            col = col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(label(t("Publish to")))
                    .child(
                        div()
                            .w(px(240.))
                            .child(Input::new(&ui.mqtt_topic.input).small()),
                    )
                    .child(self.qos_box(
                        "publish-qos".into(),
                        d.mqtt.qos,
                        false,
                        Rc::new(|d, q| d.mqtt.qos = q),
                        cx,
                    ))
                    .child(
                        Checkbox::new("retain")
                            .label(t("Retain"))
                            .checked(d.mqtt.retain)
                            .tooltip(t("The broker keeps it for whoever subscribes later"))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(d) = draft(&mut this.wb) {
                                    d.mqtt.retain = *on;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        let socketio = d.method == "SOCKETIO";
        if socketio {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label(t("Event")))
                    .child(div().w(px(220.)).child(Input::new(&ui.event.input).small()))
                    .child(
                        Checkbox::new("ack")
                            .label(t("Ack"))
                            .checked(c.ack)
                            .tooltip(t(
                                "Ask the server to acknowledge it: its answer shows as \"ack\" with the same number",
                            ))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.wb.compose.ack = *on;
                                cx.notify();
                            })),
                    ),
            );
        }
        let send = Button::new("compose-send")
            .primary()
            .small()
            .label(t("Send"))
            .disabled(!can_send)
            .tooltip(match can_send {
                true => t("Send"),
                false => t("Connect first"),
            })
            .on_click(cx.listener(|this, _, _, cx| this.send_message(cx)));
        let mut side = div()
            .w(px(96.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(send);
        if d.method == "WS" {
            let names = [t("Text"), "Base64", "Hex"];
            let current = c.encoding.min(2);
            let this = cx.entity().downgrade();
            side = side.child(
                Button::new("ws-encoding")
                    .outline()
                    .xsmall()
                    .label(names[current])
                    .dropdown_caret(true)
                    .tooltip(t("Base64 and hex are decoded and sent as a binary message"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for (i, name) in names.into_iter().enumerate() {
                            let this = this.clone();
                            menu =
                                menu.item(PopupMenuItem::new(name).checked(current == i).on_click(
                                    move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.wb.compose.encoding = i;
                                            this.sync(window, cx);
                                            cx.notify();
                                        });
                                    },
                                ));
                        }
                        menu
                    }),
            );
        }
        // Greyed until it looks like JSON rather than on a row that came and went: the log
        // under it moved as a message was typed.
        let json = c.text.trim_start().starts_with(['{', '[']);
        let tool = |id: &'static str, icon: Lucide, name: &'static str, pretty: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(Icon::new(icon))
                .tooltip(name)
                .disabled(!json)
                .on_click(cx.listener(move |this, _, window, cx| this.reformat(pretty, window, cx)))
        };
        side = side.child(
            div()
                .flex()
                .gap_1()
                .child(tool(
                    "compose-beautify",
                    Lucide::WandSparkles,
                    t("Beautify"),
                    true,
                ))
                .child(tool(
                    "compose-minify",
                    Lucide::Minimize2,
                    t("Minify"),
                    false,
                ))
                .child(self.saved_messages(cx)),
        );
        let reading = (self.wb.stream.as_ref()).is_some_and(|s| s.selected.is_some());
        let tall = if reading { 44. } else { 88. };
        col = col.child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Textarea::new(&ui.compose).h(px(tall))),
                )
                .child(side),
        );
        if !c.error.is_empty() {
            col = col.child(
                div()
                    .id("compose-error")
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(c.error.clone())
                    .test_support(),
            );
        }
        col
    }

    /// Under Send: keep the typed message in the request, and the list of those kept, to
    /// put one back in the box.
    fn saved_messages(&self, cx: &mut Context<Self>) -> Div {
        let saved = (self.wb.open.as_ref())
            .map(|o| o.draft.messages.clone())
            .unwrap_or_default();
        let whole = self.composed_whole();
        let new = !whole.trim().is_empty() && !saved.contains(&whole);
        let save = t("Save this message in the request");
        let label = tf("Saved messages ({})", &[&saved.len()]);
        let this = cx.entity().downgrade();
        let list = Popover::new("saved-list")
            .trigger(
                Button::new("saved-messages")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Menu)
                    .tooltip(label),
            )
            .content(move |_, _, cx| {
                let popover = cx.entity();
                let muted = cx.theme().muted_foreground;
                let rows = saved.iter().enumerate().map(|(i, message)| {
                    let first: String = message
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(60)
                        .collect();
                    let (pick, remove) = (this.clone(), this.clone());
                    let (picked, removed) = (popover.clone(), popover.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(("saved", i))
                                .ghost()
                                .small()
                                .label(first)
                                .tooltip(message.clone())
                                .on_click(move |_, window, cx| {
                                    let _ =
                                        pick.update(cx, |this, cx| this.pick_saved(i, window, cx));
                                    picked.update(cx, |p, cx| p.dismiss(window, cx));
                                }),
                        )
                        .child(
                            Button::new(("saved-remove", i))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip(t("Remove"))
                                .on_click(move |_, window, cx| {
                                    let _ = remove.update(cx, |this, cx| this.remove_saved(i, cx));
                                    removed.update(cx, |p, cx| p.dismiss(window, cx));
                                }),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(saved.is_empty(), |list| {
                        list.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(t("None yet: type a message and press the bookmark.")),
                        )
                    })
                    .children(rows)
            });
        div()
            .flex()
            .gap_1()
            .child(
                Button::new("save-message")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Star)
                    .tooltip(save)
                    .disabled(!new)
                    .on_click(cx.listener(|this, _, _, cx| this.save_message(cx))),
            )
            .child(list)
    }

    /// A QoS picker; `set` puts the one picked into the draft, and a subscription's is
    /// followed by a live connection.
    pub(crate) fn qos_box(
        &self,
        id: ElementId,
        qos: u8,
        subscribes: bool,
        set: SetQos,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        Button::new(id)
            .outline()
            .xsmall()
            .label(format!("QoS {qos}"))
            .dropdown_caret(true)
            .tooltip(t("0: at most once · 1: at least once · 2: exactly once"))
            .dropdown_menu(move |mut menu, _, _| {
                for q in 0..=2u8 {
                    let (this, set) = (this.clone(), set.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!("QoS {q}"))
                            .checked(qos == q)
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    if let Some(d) = draft(&mut this.wb) {
                                        set(d, q);
                                    }
                                    match subscribes {
                                        true => this.follow_subscriptions(window, cx),
                                        false => cx.notify(),
                                    }
                                });
                            }),
                    );
                }
                menu
            })
    }
}

pub(crate) fn orange() -> Hsla {
    theme::color(ORANGE)
}
