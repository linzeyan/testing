use std::rc::Rc;

use apitool_core::grpc::REFLECTION;
use apitool_core::i18n::t;
use apitool_core::model::{self, Body, NatsFrom, NatsSubject, Request, Topic};
use apitool_core::nats::{Command, KvOp};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::stream::{Field, draft, orange, slot};
use crate::window::ApiWindow;

fn from_name(f: NatsFrom) -> &'static str {
    match f {
        NatsFrom::New => t("New messages"),
        NatsFrom::All => t("From the first"),
        NatsFrom::Last => t("The last one on"),
    }
}

impl ApiWindow {
    /// The open request's connection, while it's up.
    pub(crate) fn live(&self) -> bool {
        let path = self.wb.open.as_ref().map(|o| &o.path);
        (self.wb.stream.as_ref()).is_some_and(|s| s.live && Some(&s.path) == path)
    }

    /// Has a connection follow the request's topics or subjects, once an edit is finished.
    pub(crate) fn follow_subscriptions(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let vars = self.wb.all_vars();
        if let Some(open) = &self.wb.open
            && let Some(s) = self.wb.stream.as_ref().filter(|s| s.path == open.path)
        {
            s.resubscribe(&open.draft, &vars);
        }
        cx.notify();
    }

    /// Fields for each topic and subject row of the open draft.
    pub(crate) fn sync_rows(
        &mut self,
        (topics, subjects): (usize, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.streams.topics.len() != topics {
            self.streams.topics = (0..topics)
                .map(|i| {
                    let at = slot(move |wb| Some(&mut draft(wb)?.mqtt.topics.get_mut(i)?.filter));
                    let done = Some(Self::follow_subscriptions as _);
                    Field::new("sensors/+/temperature", at, done, window, cx)
                })
                .collect();
        }
        if self.streams.subjects.len() != subjects {
            self.streams.subjects = (0..subjects)
                .map(|i| {
                    let done = Some(Self::follow_subscriptions as _);
                    [
                        Field::new(
                            "orders.*.created",
                            slot(move |wb| Some(&mut draft(wb)?.nats.subjects.get_mut(i)?.subject)),
                            done,
                            window,
                            cx,
                        ),
                        Field::new(
                            t("Stream (JetStream)"),
                            slot(move |wb| Some(&mut draft(wb)?.nats.subjects.get_mut(i)?.stream)),
                            done,
                            window,
                            cx,
                        ),
                        Field::new(
                            t("Queue group"),
                            slot(move |wb| Some(&mut draft(wb)?.nats.subjects.get_mut(i)?.queue)),
                            done,
                            window,
                            cx,
                        ),
                    ]
                })
                .collect();
        }
        let fields = (self.streams.topics.iter()).chain(self.streams.subjects.iter().flatten());
        for field in fields {
            field.sync(&mut self.wb, window, cx);
        }
    }

    fn edit_draft(
        &mut self,
        follow: bool,
        edit: impl FnOnce(&mut Request),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(d) = draft(&mut self.wb) {
            edit(d);
        }
        self.sync(window, cx);
        match follow {
            true => self.follow_subscriptions(window, cx),
            false => cx.notify(),
        }
    }

    fn note(&self, text: &str, cx: &mut Context<Self>) -> Div {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text.to_owned())
    }

    pub(crate) fn topics_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let note = match self.live() {
            true => t("Connected: a change is (un)subscribed as soon as you finish it."),
            false => t("Subscribed to on Connect. + matches one level, # everything below."),
        };
        let rows = (open.draft.mqtt.topics.iter().enumerate())
            .filter_map(|(i, topic)| {
                let field = self.streams.topics.get(i)?;
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Checkbox::new(("topic-on", i))
                                .checked(topic.enabled)
                                .on_click(cx.listener(move |this, on: &bool, window, cx| {
                                    let on = *on;
                                    this.edit_draft(
                                        true,
                                        |d| {
                                            if let Some(t) = d.mqtt.topics.get_mut(i) {
                                                t.enabled = on;
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .child(div().flex_1().child(Input::new(&field.input).small()))
                        .child(self.qos_box(
                            ("topic-qos", i).into(),
                            topic.qos,
                            true,
                            Rc::new(move |d, q| {
                                if let Some(t) = d.mqtt.topics.get_mut(i) {
                                    t.qos = q;
                                }
                            }),
                            cx,
                        ))
                        .child(
                            Button::new(("topic-remove", i))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Delete)
                                .tooltip(t("Remove"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_draft(
                                        true,
                                        |d| {
                                            if i < d.mqtt.topics.len() {
                                                d.mqtt.topics.remove(i);
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        ),
                )
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.note(note, cx))
            .children(rows)
            .child(
                div().child(
                    Button::new("topic-add")
                        .ghost()
                        .small()
                        .icon(IconName::Plus)
                        .label(t("Topic"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.edit_draft(
                                false,
                                |d| d.mqtt.topics.push(Topic::default()),
                                window,
                                cx,
                            )
                        })),
                ),
            )
            .into_any_element()
    }

    pub(crate) fn subjects_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let live = self.live();
        let note = match live {
            true => t("Connected: a change is (un)subscribed as soon as you finish it."),
            false => t("Subscribed to on Connect. * matches one token, > everything after."),
        };
        let rows = (open.draft.nats.subjects.iter().enumerate())
            .filter_map(|(i, s)| {
                let [subject, stream, queue] = self.streams.subjects.get(i)?;
                let place = match s.stream.trim().is_empty() {
                    true => div()
                        .w(px(140.))
                        .id(("subject-queue", i))
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(t(
                                "Subscribers sharing a queue group get each message once between them",
                            ))
                            .build(window, cx)
                        })
                        .child(Input::new(&queue.input).small())
                        .test_support()
                        .into_any_element(),
                    false => {
                        let this = cx.entity().downgrade();
                        let current = s.from;
                        Button::new(("nats-from", i))
                            .outline()
                            .xsmall()
                            .w(px(140.))
                            .label(from_name(current))
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for f in [NatsFrom::New, NatsFrom::All, NatsFrom::Last] {
                                    let this = this.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(from_name(f))
                                            .checked(current == f)
                                            .on_click(move |_, window, cx| {
                                                let _ = this.update(cx, |this, cx| {
                                                    this.edit_draft(
                                                        true,
                                                        |d| {
                                                            if let Some(s) = d.nats.subjects.get_mut(i) {
                                                                s.from = f;
                                                            }
                                                        },
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            }),
                                    );
                                }
                                menu
                            })
                            .into_any_element()
                    }
                };
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Checkbox::new(("subject-on", i))
                                .checked(s.enabled)
                                .on_click(cx.listener(move |this, on: &bool, window, cx| {
                                    let on = *on;
                                    this.edit_draft(
                                        true,
                                        |d| {
                                            if let Some(s) = d.nats.subjects.get_mut(i) {
                                                s.enabled = on;
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .child(div().flex_1().child(Input::new(&subject.input).small()))
                        .child(div().w(px(140.)).child(Input::new(&stream.input).small()))
                        .child(place)
                        .child(
                            Button::new(("subject-remove", i))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Delete)
                                .tooltip(t("Remove"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_draft(
                                        true,
                                        |d| {
                                            if i < d.nats.subjects.len() {
                                                d.nats.subjects.remove(i);
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        ),
                )
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.note(note, cx))
            .children(rows)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("subject-add")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .label(t("Subject"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_draft(
                                    false,
                                    |d| d.nats.subjects.push(NatsSubject::default()),
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("list-streams")
                            .ghost()
                            .small()
                            .icon(IconName::Menu)
                            .label(t("List streams"))
                            .disabled(!live)
                            .tooltip(match live {
                                true => t("Lists the server's streams in the log"),
                                false => t("Connect first"),
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.nats_command(Command::Streams);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn nats_command(&self, command: Command) {
        let path = self.wb.open.as_ref().map(|o| &o.path);
        if let Some(s) = self.wb.stream.as_ref().filter(|s| Some(&s.path) == path) {
            s.nats(command);
        }
    }

    fn kv(&mut self, op: impl FnOnce(&dyn Fn(&str) -> String, &model::Nats) -> KvOp) {
        let vars = self.wb.all_vars();
        let Some(open) = &self.wb.open else { return };
        let r = |s: &str| model::resolve(s, &vars, &mut Vec::new());
        let n = &open.draft.nats;
        let bucket = r(n.bucket.trim());
        let op = op(&r, n);
        self.nats_command(Command::Kv { bucket, op });
    }

    pub(crate) fn kv_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let live = self.live();
        let n = &open.draft.nats;
        let (bucket, key) = (!n.bucket.trim().is_empty(), !n.key.trim().is_empty());
        let ui = &self.streams;
        let row = |name: &str, field: &Field| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(64.)).text_sm().child(name.to_owned()))
                .child(div().w(px(360.)).child(Input::new(&field.input).small()))
        };
        let note = match live {
            true => t("Results go to the log, with the messages."),
            false => t("Connect first: these act on the live connection."),
        };
        let note = self.note(note, cx);
        type Op = fn(&dyn Fn(&str) -> String, &model::Nats) -> KvOp;
        let button =
            |id: &'static str, on: bool, name: &'static str, hint: &'static str, op: Op| {
                Button::new(id)
                    .outline()
                    .small()
                    .label(name)
                    .tooltip(hint)
                    .disabled(!(live && on))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.kv(op);
                        cx.notify();
                    }))
            };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note)
            .child(row(t("Bucket"), &ui.bucket))
            .child(row(t("Key"), &ui.key))
            .child(row(t("Value"), &ui.value))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(button(
                        "kv-get",
                        bucket && key,
                        t("Get"),
                        t("The key's value and revision"),
                        |r, n| KvOp::Get(r(n.key.trim())),
                    ))
                    .child(button(
                        "kv-put",
                        bucket && key,
                        t("Put"),
                        t("Stores the value under the key"),
                        |r, n| KvOp::Put(r(n.key.trim()), r(&n.value)),
                    ))
                    .child(button(
                        "kv-delete",
                        bucket && key,
                        t("Delete"),
                        t("Deletes the key; its history stays"),
                        |r, n| KvOp::Delete(r(n.key.trim())),
                    ))
                    .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
                    .child(button(
                        "kv-keys",
                        bucket,
                        t("Keys"),
                        t("Lists the bucket's keys"),
                        |_, _| KvOp::Keys,
                    ))
                    .child(button(
                        "kv-watch",
                        bucket,
                        t("Watch"),
                        t("Shows each change from now on; Key may be a pattern (app.>), empty: all"),
                        |r, n| KvOp::Watch(r(n.key.trim())),
                    ))
                    .child(button(
                        "kv-unwatch",
                        bucket,
                        t("Stop watching"),
                        t("Ends this bucket's watches"),
                        |_, _| KvOp::Unwatch,
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn properties_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.wb.open else {
            return div().into_any_element();
        };
        let v5 = open.draft.effective_settings().mqtt_v5;
        let ui = &self.streams;
        let muted = cx.theme().muted_foreground;
        let row = |name: &str, input: AnyElement, hint: &str| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(110.)).text_sm().child(name.to_owned()))
                .child(div().w(px(240.)).child(input))
                .child(div().text_sm().text_color(muted).child(hint.to_owned()))
        };
        let properties = div()
            .relative()
            .child(ui.properties.clone())
            .when(!v5, |table| {
                table.child(
                    div()
                        .id("mqtt-properties-off")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(cx.theme().background.opacity(0.5))
                        .test_support(),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!v5, |tab| {
                tab.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(orange())
                                .child(t("Message properties need MQTT 5.0.")),
                        )
                        .child(
                            Button::new("use-mqtt5")
                                .outline()
                                .xsmall()
                                .label(t("Use MQTT 5.0"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.edit_draft(
                                        false,
                                        |d| d.settings.mqtt_v5 = true,
                                        window,
                                        cx,
                                    )
                                })),
                        ),
                )
            })
            .child(row(
                t("Content type"),
                Input::new(&ui.content_type.input)
                    .small()
                    .disabled(!v5)
                    .into_any_element(),
                t("What the payload is, for the receiver"),
            ))
            .child(row(
                t("Response topic"),
                Input::new(&ui.response_topic.input)
                    .small()
                    .disabled(!v5)
                    .into_any_element(),
                t("Where the receiver should answer"),
            ))
            .child(row(
                t("Expires after"),
                Input::new(&ui.expiry)
                    .small()
                    .disabled(!v5)
                    .suffix("s")
                    .into_any_element(),
                t("0: the broker keeps it until it's delivered"),
            ))
            .child(properties)
            .when(v5, |tab| {
                tab.child(self.note(t("Sent with every message you publish."), cx))
            })
            .into_any_element()
    }

    /// The gRPC row under the URL: the .proto (empty: ask the server), reload, the method
    /// and a body made up for it.
    pub(crate) fn grpc_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(open), Some(source)) = (&self.wb.open, self.grpc_source()) else {
            return div().into_any_element();
        };
        let rpc = open.draft.rpc.clone();
        let reflection = source.starts_with(REFLECTION);
        let browse = Button::new("proto-browse")
            .ghost()
            .xsmall()
            .icon(IconName::FolderOpen)
            .tooltip(t("Choose a file"))
            .on_click(cx.listener(|_, _, window, cx| {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: None,
                });
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = paths.await else {
                        return;
                    };
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let _ = this.update_in(cx, |this, window, cx| {
                        let path = path.display().to_string();
                        this.wb.ws.picked(&path);
                        this.wb.grpc_methods = None;
                        this.edit_draft(false, |d| d.proto = path, window, cx);
                    });
                })
                .detach();
            }));
        let reload = Button::new("grpc-reload")
            .ghost()
            .xsmall()
            .icon(IconName::RefreshCw)
            .tooltip(match reflection {
                true => t("Ask the server for its methods (gRPC reflection)"),
                false => t("Reload .proto"),
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(source) = this.grpc_source() {
                    if source.starts_with(REFLECTION) {
                        let repaint = this.repaint.clone();
                        this.wb.reflect(&repaint);
                    }
                    let methods = apitool_core::grpc::methods(&source);
                    this.wb.grpc_methods = Some((source, methods));
                }
                cx.notify();
            }));
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .pb_2()
            .child(div().text_sm().child(t("Proto")))
            .child(
                div()
                    .w(relative(0.35))
                    .min_w(px(200.))
                    .child(Input::new(&self.streams.proto.input).small()),
            )
            .child(browse)
            .child(reload);
        let list = (self.wb.grpc_methods.as_ref())
            .filter(|(p, _)| *p == source)
            .map(|(_, list)| list.clone());
        match list {
            Some(Ok(list)) => {
                let shown = match rpc.is_empty() {
                    true => t("Select method").to_owned(),
                    false => rpc.clone(),
                };
                let this = cx.entity().downgrade();
                let current = rpc.clone();
                let picker = Button::new("rpc")
                    .outline()
                    .small()
                    .label(shown)
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for m in &list {
                            let kind = match (m.client_streaming, m.server_streaming) {
                                (false, false) => "",
                                (false, true) => t("  · server stream"),
                                (true, false) => t("  · client stream"),
                                (true, true) => t("  · bidi stream"),
                            };
                            let (this, name) = (this.clone(), m.name.clone());
                            menu = menu.item(
                                PopupMenuItem::new(format!("{}{kind}", m.name))
                                    .checked(current == m.name)
                                    .on_click(move |_, window, cx| {
                                        let name = name.clone();
                                        let _ = this.update(cx, |this, cx| {
                                            this.edit_draft(false, |d| d.rpc = name, window, cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    });
                let fill = Button::new("fill-body")
                    .ghost()
                    .small()
                    .label(t("Fill body"))
                    .tooltip(t(
                        "Replace the body with a request message, each field a random value of its type",
                    ))
                    .disabled(rpc.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let Some(source) = this.grpc_source() else { return };
                        let rpc = (this.wb.open.as_ref()).map_or(String::new(), |o| o.draft.rpc.clone());
                        match apitool_core::grpc::template(&source, &rpc) {
                            Ok(text) => this.edit_draft(false, |d| d.body = Body::Json { text }, window, cx),
                            Err(e) => {
                                (this.wb.status, this.wb.failed) = (e.clone(), e);
                                cx.notify();
                            }
                        }
                    }));
                bar = bar
                    .child(div().flex_1().min_w(px(160.)).child(picker))
                    .child(fill);
            }
            Some(Err(e)) if reflection => {
                bar = bar.child(
                    div()
                        .id("grpc-error")
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(e)
                        .test_support(),
                );
            }
            Some(Err(e)) => {
                let first = e.lines().next().unwrap_or_default().to_owned();
                bar = bar.child(
                    div()
                        .id("grpc-error")
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(e.clone()).build(window, cx)
                        })
                        .child(first)
                        .test_support(),
                );
            }
            None => {}
        }
        bar.into_any_element()
    }
}
