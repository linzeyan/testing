use apitool_core::capture::{Act, Rule};
use apitool_core::i18n::{fill, t, tf};
use apitool_core::workbench::background::capture_view;
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use apitool_core::workbench::palette::{GREEN, ORANGE, RED, method_rgb, status_rgb};
use apitool_core::workbench::tasks::listening_on;
use apitool_core::workbench::text::{
    BytesView, UTC_OFFSET, applied_text, captured_request, clock, flow_method, flow_text,
    human_size, trust_steps,
};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::{corner_dot, named};
use crate::stream::{Field, slot};
use crate::theme;
use crate::window::ApiWindow;

/// A rule's text fields: its URL, and the one or two its kind takes.
struct RuleFields {
    url: Entity<InputState>,
    a: Entity<InputState>,
    b: Entity<InputState>,
}

/// The capture pane's own state: its fields, and which of its sections are open.
pub(crate) struct CaptureFields {
    pub port: Entity<InputState>,
    pub filter: Field,
    pub held: Entity<TextareaState>,
    /// The held exchange the box was filled from.
    held_shown: Option<(u64, bool)>,
    rules: Vec<RuleFields>,
    /// The kind of each rule the fields were made for.
    rule_kinds: Vec<usize>,
    trust_open: bool,
    rules_open: bool,
    flows: UniformListScrollHandle,
    rows: usize,
    /// Whether the filter's hint was set for the connections.
    hinted: Option<bool>,
    _subscriptions: Vec<Subscription>,
    rule_subscriptions: Vec<Subscription>,
}

/// The kinds of rule, as the pane offers them.
fn kinds() -> [(&'static str, Act); 6] {
    [
        (t("Map Local"), Act::MapLocal(String::new())),
        (t("Map Remote"), Act::MapRemote(String::new())),
        (
            t("Request header"),
            Act::RequestHeader(String::new(), String::new()),
        ),
        (
            t("Response header"),
            Act::ResponseHeader(String::new(), String::new()),
        ),
        (
            t("Throttle"),
            Act::Throttle {
                delay_ms: 500,
                kib_per_s: 0,
            },
        ),
        (
            t("Breakpoint"),
            Act::Breakpoint {
                request: true,
                response: true,
            },
        ),
    ]
}

fn kind_of(act: &Act) -> usize {
    match act {
        Act::MapLocal(_) => 0,
        Act::MapRemote(_) => 1,
        Act::RequestHeader(..) => 2,
        Act::ResponseHeader(..) => 3,
        Act::Throttle { .. } => 4,
        Act::Breakpoint { .. } => 5,
    }
}

/// A rule's texts: its URL, then what its kind takes.
fn rule_texts(rule: &Rule) -> [String; 3] {
    let url = rule.url.clone();
    match &rule.act {
        Act::MapLocal(s) | Act::MapRemote(s) => [url, s.clone(), String::new()],
        Act::RequestHeader(name, value) | Act::ResponseHeader(name, value) => {
            [url, name.clone(), value.clone()]
        }
        Act::Throttle {
            delay_ms,
            kib_per_s,
        } => [url, delay_ms.to_string(), kib_per_s.to_string()],
        Act::Breakpoint { .. } => [url, String::new(), String::new()],
    }
}

/// Writes field `at` (0 the URL) of `rule`; true when that changed it.
fn set_rule_text(rule: &mut Rule, at: usize, text: &str) -> bool {
    if rule_texts(rule)[at] == text {
        return false;
    }
    let number = |s: &str, most: u64| s.trim().parse::<u64>().ok().map(|n| n.min(most));
    match (at, &mut rule.act) {
        (0, _) => rule.url = text.to_owned(),
        (1, Act::MapLocal(s) | Act::MapRemote(s)) => *s = text.to_owned(),
        (1, Act::RequestHeader(name, _) | Act::ResponseHeader(name, _)) => *name = text.to_owned(),
        (2, Act::RequestHeader(_, value) | Act::ResponseHeader(_, value)) => {
            *value = text.to_owned()
        }
        (1, Act::Throttle { delay_ms, .. }) => match number(text, 60_000) {
            Some(n) => *delay_ms = n,
            None => return false,
        },
        (2, Act::Throttle { kib_per_s, .. }) => match number(text, 1_000_000) {
            Some(n) => *kib_per_s = n,
            None => return false,
        },
        _ => return false,
    }
    true
}

/// The hints of a rule's fields after its URL.
fn rule_hints(kind: usize) -> [&'static str; 2] {
    match kind {
        0 => [t("File to answer with"), ""],
        1 => ["http://localhost:3000", ""],
        2 | 3 => [t("Name"), t("Value (empty: removed)")],
        4 => ["500", "0"],
        _ => ["", ""],
    }
}

impl CaptureFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("9090"));
        let filter = Field::new(
            t("Filter by URL or method"),
            slot(|wb| Some(&mut wb.capture.as_mut()?.filter)),
            None,
            window,
            cx,
        );
        let held = cx.new(|cx| TextareaState::new(window, cx).rows(10));
        let subscriptions = vec![
            cx.subscribe_in(&port, window, |this, port, event, _, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let typed = port.read(cx).value().trim().parse::<u16>();
                let now = this.wb.capture.as_ref().map(|v| v.port);
                if let Ok(p @ 1..) = typed
                    && now != Some(p)
                {
                    this.wb.set_capture_port(p);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&held, window, |this, held, event, _, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let text = held.read(cx).value().to_string();
                let shown = this.capture_ui.held_shown;
                if let Some(view) = &this.wb.capture
                    && let Some(first) = view.controls.paused.lock().unwrap().first_mut()
                    && shown == Some((first.id, first.response))
                {
                    first.text = text;
                }
            }),
        ];
        Self {
            port,
            filter,
            held,
            held_shown: None,
            rules: Vec::new(),
            rule_kinds: Vec::new(),
            trust_open: false,
            rules_open: false,
            flows: UniformListScrollHandle::new(),
            rows: 0,
            hinted: None,
            _subscriptions: subscriptions,
            rule_subscriptions: Vec::new(),
        }
    }

    /// The URL field of rule `ix`, and the one or two after it.
    #[cfg(test)]
    pub(crate) fn rule_inputs(&self, ix: usize) -> [EntityId; 3] {
        let r = &self.rules[ix];
        [r.url.entity_id(), r.a.entity_id(), r.b.entity_id()]
    }
}

/// Puts the system's proxy back when the window goes, as the capture it pointed at does.
pub(crate) fn capture_hooks(cx: &mut Context<ApiWindow>) -> Vec<Subscription> {
    vec![
        cx.on_release(|this, _| this.wb.restore_system_proxy()),
        cx.on_app_quit(|this, _| {
            this.wb.restore_system_proxy();
            async {}
        }),
    ]
}

impl ApiWindow {
    /// The capture pane's state once it shows, and its fields filled from it.
    pub(crate) fn sync_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wb.capture_shown && self.wb.capture.is_none() {
            self.wb.capture = Some(capture_view(&self.repaint, &self.wb.ws));
        }
        // A server whose task ended is gone: Start again.
        self.wb.capturing();
        let Some(view) = &mut self.wb.capture else {
            self.capture_ui.held_shown = None;
            return;
        };
        if view.conns_shown && self.wb.capture_shown {
            let repaint = self.repaint.clone();
            view.conns.refresh(move || repaint.now());
        }
        let port = view.port.to_string();
        let conns = view.conns_shown;
        let held = (view.controls.paused.lock().unwrap().first())
            .map(|p| ((p.id, p.response), p.text.clone()));
        let rules = view.controls.rules.lock().unwrap().clone();
        let ui = &mut self.capture_ui;
        ui.filter.sync(&mut self.wb, window, cx);
        let typed = ui.port.read(cx).value().trim().parse::<u16>().ok();
        if typed.map(|p| p.to_string()) != Some(port.clone()) {
            ui.port.update(cx, |i, cx| i.set_value(port, window, cx));
        }
        if ui.hinted != Some(conns) {
            let hint = match conns {
                true => t("Filter by process, address or state"),
                false => t("Filter by URL or method"),
            };
            (ui.filter.input).update(cx, |i, cx| i.set_placeholder(hint, window, cx));
            ui.hinted = Some(conns);
        }
        match held {
            Some((at, text)) if ui.held_shown != Some(at) => {
                ui.held.update(cx, |i, cx| i.set_value(text, window, cx));
                ui.held_shown = Some(at);
            }
            None => ui.held_shown = None,
            _ => {}
        }
        self.sync_rules(&rules, window, cx);
    }

    /// One row of fields per rule, made again when rules come or go or change kind.
    fn sync_rules(&mut self, rules: &[Rule], window: &mut Window, cx: &mut Context<Self>) {
        let kinds: Vec<usize> = rules.iter().map(|r| kind_of(&r.act)).collect();
        if kinds != self.capture_ui.rule_kinds {
            let mut subscriptions = Vec::new();
            let fields = (kinds.iter().enumerate())
                .map(|(ix, kind)| {
                    let [a, b] = rule_hints(*kind);
                    let mut made = [t("URL, * for any part"), a, b]
                        .map(|hint| cx.new(|cx| InputState::new(window, cx).placeholder(hint)));
                    for (at, input) in made.iter_mut().enumerate() {
                        subscriptions.push(cx.subscribe_in(
                            &*input,
                            window,
                            move |this, input, event, _, cx| {
                                if matches!(event, InputEvent::Change) {
                                    let text = input.read(cx).value().to_string();
                                    this.rule_typed(ix, at, &text, cx);
                                }
                            },
                        ));
                    }
                    let [url, a, b] = made;
                    RuleFields { url, a, b }
                })
                .collect();
            let ui = &mut self.capture_ui;
            (ui.rules, ui.rule_kinds, ui.rule_subscriptions) = (fields, kinds, subscriptions);
        }
        for (rule, fields) in rules.iter().zip(&self.capture_ui.rules) {
            let texts = rule_texts(rule);
            for (input, text) in [&fields.url, &fields.a, &fields.b].into_iter().zip(texts) {
                if input.read(cx).value().as_ref() != text {
                    input.update(cx, |i, cx| i.set_value(text, window, cx));
                }
            }
        }
    }

    fn rule_typed(&mut self, ix: usize, at: usize, text: &str, cx: &mut Context<Self>) {
        let Some(view) = &self.wb.capture else {
            return;
        };
        let changed = (view.controls.rules.lock().unwrap().get_mut(ix))
            .is_some_and(|rule| set_rule_text(rule, at, text));
        if changed {
            self.wb.keep_capture_rules();
            cx.notify();
        }
    }

    /// Changes the rules as `edit` does, keeps them and shows them.
    fn edit_rules(
        &mut self,
        edit: impl FnOnce(&mut Vec<Rule>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = &self.wb.capture {
            edit(&mut view.controls.rules.lock().unwrap());
            self.wb.keep_capture_rules();
        }
        self.capture_changed(window, cx);
    }

    fn capture_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn show_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (
            self.wb.capture_shown,
            self.wb.runner_shown,
            self.wb.folder_shown,
        ) = (true, false, false);
        self.capture_changed(window, cx);
    }

    /// The capture's chip among the pages', while it's there.
    pub(crate) fn capture_chip(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.wb.capture_shown && self.wb.capture.is_none() {
            return None;
        }
        let live = (self.wb.capture.as_ref()).is_some_and(|c| c.server.is_some());
        let lit = self.wb.capture_shown;
        let muted = cx.theme().muted_foreground;
        Some(
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .id("capture-chip")
                        .role(Role::Button)
                        .px_2()
                        .py_1()
                        .rounded(cx.theme().radius)
                        .text_sm()
                        .cursor_pointer()
                        .when(lit, |c| c.bg(cx.theme().secondary).font_semibold())
                        .when(!lit, |c| c.text_color(muted))
                        .child(
                            div()
                                .relative()
                                .child(t("Capture"))
                                .when(live, |c| c.child(corner_dot(theme::color(GREEN)))),
                        )
                        .on_click(cx.listener(|this, _, w, cx| this.show_capture(w, cx)))
                        .test_support(),
                )
                .child(
                    Button::new("capture-chip-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Stops capturing and drops what it captured"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.close_capture();
                            this.capture_changed(window, cx);
                        })),
                ),
        )
    }

    /// The mock server while it answers, and the way into the capture, which says where
    /// it listens.
    pub(crate) fn capture_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mock = self.wb.mock.as_ref().map(|m| {
            let url = m.url.clone();
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(dot(GREEN))
                .child(
                    Button::new("mock-url")
                        .ghost()
                        .xsmall()
                        .label(tf("Mock {}", &[&m.url]))
                        .tooltip(tf(
                            "Answers with the saved examples of {}. Click to copy the URL.",
                            &[&m.folder],
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                            this.wb.status = t("Copied the mock server URL").into();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("mock-stop")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Square)
                        .label(t("Stop"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.wb.mock = None;
                            this.wb.status = t("Mock server stopped").into();
                            cx.notify();
                        })),
                )
        });
        let view = self.wb.capture.as_ref();
        let at = view.and_then(|v| v.server.as_ref()).map(|s| s.addr);
        let label = match at {
            Some(addr) if view.is_some_and(|c| c.system) => tf(
                "Capturing on {}, as the system proxy",
                &[&listening_on(view, addr)],
            ),
            Some(addr) => tf("Capturing on {}", &[&listening_on(view, addr)]),
            None => t("Capture").into(),
        };
        div()
            .id("capture-bar")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .children(mock)
            .child(
                Button::new("capture")
                    .ghost()
                    .xsmall()
                    .when(at.is_some(), |b| b.child(dot(GREEN)))
                    .label(label)
                    .tooltip(t(
                        "Capture what apps send through a local HTTP or SOCKS proxy",
                    ))
                    .on_click(cx.listener(|this, _, w, cx| this.show_capture(w, cx))),
            )
    }

    /// The capture page: where it listens, decrypting and its CA, the rules, a held
    /// exchange, and the flows or the system's connections.
    pub(crate) fn capture_page(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.wb.capture.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let listening = view.server.as_ref().map(|s| s.addr);
        let decrypting = view.controls.decrypt.lock().unwrap().is_some();
        let (open, pointing, port) = (view.open, view.system, view.port);
        let lan = (view.server.as_ref()).and_then(|s| s.lan);
        let lan = lan.map_or(t("this machine's address").to_owned(), |ip| ip.to_string());
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_lg().font_semibold().child(t("Capture")));
        top = match listening {
            None => top
                .child(t("Port"))
                .child(
                    div()
                        .id("capture-port")
                        .w(px(80.))
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(t(
                                "Apps set to this port find the capture there after every start",
                            ))
                            .build(window, cx)
                        })
                        .child(Input::new(&self.capture_ui.port).small()),
                )
                .child(
                    Button::new("capture-start")
                        .primary()
                        .small()
                        .label(t("Start capturing"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.start_capture(&this.repaint.clone());
                            this.capture_changed(window, cx);
                        })),
                ),
            Some(addr) => {
                let on = listening_on(Some(view), addr);
                top.child(dot(GREEN))
                    .child(named("capture-listening", tf("Listening on {}", &[&on])))
                    .child(
                        Button::new("capture-copy-address")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .tooltip(t("Copy the address"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(addr.to_string()))
                            }),
                    )
                    .child(
                        Button::new("capture-stop")
                            .small()
                            .icon(IconName::Square)
                            .label(t("Stop"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.stop_capture();
                                this.capture_changed(window, cx);
                            })),
                    )
            }
        };
        top = top
            .child(
                Checkbox::new("capture-open")
                    .label(t("Other devices too"))
                    .checked(open)
                    .disabled(listening.is_some())
                    .tooltip(match listening {
                        None => t(
                            "Listens on every network interface, not only 127.0.0.1, so WSL, a VM or a phone can use it. Anyone who can reach this machine can then send through it; Windows may ask to let apitool accept connections.",
                        ),
                        Some(_) => t("Stop first: it applies when capturing starts"),
                    })
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        this.wb.let_devices_in(*on);
                        this.capture_changed(window, cx);
                    })),
            )
            .child(
                Checkbox::new("capture-system")
                    .label(t("Use as the system proxy"))
                    .checked(pointing)
                    .disabled(listening.is_none())
                    .tooltip(match listening {
                        Some(_) => t(
                            "Points the system's HTTP and HTTPS proxy here; Stop or quitting puts back what was set",
                        ),
                        None => t("Start capturing first"),
                    })
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        this.wb.use_as_system_proxy(*on);
                        this.capture_changed(window, cx);
                    })),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                Checkbox::new("capture-decrypt")
                    .label(t("Decrypt HTTPS"))
                    .checked(decrypting)
                    .tooltip(t(
                        "Reads HTTPS too: each host gets a certificate from apitool's CA, which apps must trust",
                    ))
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        this.wb.set_decrypt(*on);
                        this.capture_changed(window, cx);
                    })),
            )
            .child(
                Button::new("capture-export-ca")
                    .small()
                    .label(t("Export CA certificate…"))
                    .tooltip(t(
                        "Add it to the trusted roots of the system (Keychain Access, certmgr) or of the app",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.ask_export_ca(window, cx))),
            );
        let addr = listening.map_or(format!("127.0.0.1:{port}"), |a| a.to_string());
        let hint = match decrypting {
            false => t(
                "Set {} as the HTTP or SOCKS proxy of an app or of the system: what it sends shows here, forwarded with apitool's network settings. HTTPS shows as tunnels, their host and size only.",
            ),
            true => t(
                "Set {} as the HTTP or SOCKS proxy of an app or of the system: what it sends shows here, forwarded with apitool's network settings. HTTPS is decrypted: an app that doesn't trust apitool's CA fails to connect.",
            ),
        };
        let note = |text: String| div().text_sm().text_color(muted).child(text);
        let mut page = div()
            .id("capture-page")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(top)
            .child(note(fill(hint, &[&addr])));
        if let (true, Some(addr)) = (open, listening) {
            let port = addr.port();
            page = page.child(note(tf(
                "From another device or a VM: {}:{}. From WSL 2: the Windows host's address, which `ip route show default | cut -d' ' -f3` prints in WSL, port {}; with mirrored networking, 127.0.0.1 works as is.",
                &[&lan, &port, &port],
            )));
        }
        if decrypting {
            let port = listening.map_or(port, |a| a.port());
            page = page.child(self.trust_section(port, &lan, cx));
        }
        page = page
            .child(self.rules_section(cx))
            .children(self.held_box(cx))
            .child(self.flows_section(cx));
        Some(page.into_any_element())
    }

    fn ask_export_ca(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // .crt: what Windows opens by double-click, and Debian's update-ca-certificates and
        // Android's installer take; PEM inside, as all of them read.
        let to = cx.prompt_for_new_path(&self.wb.downloads(), Some("apitool-capture-ca.crt"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(to))) = to.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.wb.export_ca(&to.display().to_string());
                    this.capture_changed(window, cx);
                });
            }
        })
        .detach();
    }

    /// A section's heading, which opens and closes it.
    fn heading(
        id: &'static str,
        label: String,
        open: bool,
        toggle: fn(&mut ApiWindow),
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .icon(match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            })
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }))
    }

    /// How to have apps trust the CA, a tab per system or kind of app.
    fn trust_section(&self, port: u16, lan: &str, cx: &mut Context<Self>) -> Div {
        let open = self.capture_ui.trust_open;
        let head = Self::heading(
            "capture-trust",
            t("Trusting apitool's CA").into(),
            open,
            |this| this.capture_ui.trust_open = !this.capture_ui.trust_open,
            cx,
        );
        let mut section = div().flex().flex_col().gap_2().child(head);
        let Some(view) = self.wb.capture.as_ref().filter(|_| open) else {
            return section;
        };
        let muted = cx.theme().muted_foreground;
        let tabs = [
            "macOS",
            "Windows",
            "Linux, WSL",
            "Firefox",
            t("Command line"),
            t("Phones"),
        ];
        let picked = view.trust;
        section = section
            .when(view.renewed, |s| {
                s.child(named("capture-renewed", t(
                    "This is a new CA. Take the old one back first (each tab shows how), then export and trust this one: both have the same name, so taking one back by name removes both.",
                )).text_color(theme::color(ORANGE)))
            })
            .child(div().flex().flex_wrap().gap_1().children(
                tabs.into_iter().enumerate().map(|(i, name)| {
                    Button::new(("trust-tab", i))
                        .small()
                        .label(name)
                        .selected(i == picked)
                        .toggled(i == picked)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(view) = &mut this.wb.capture {
                                view.trust = i;
                            }
                            cx.notify();
                        }))
                }),
            ))
            .when(view.ca_file.is_none(), |s| {
                s.child(div().text_sm().text_color(muted).child(t(
                    "Save it with Export CA certificate… first: the commands then name the file.",
                )))
            });
        let file = view.ca_file.as_deref().unwrap_or("apitool-capture-ca.crt");
        let mono = cx.theme().mono_font_family.clone();
        let mut codes = 0usize;
        let steps = trust_steps(picked, file, port, lan, cfg!(windows));
        for (step, (text, code)) in steps.into_iter().enumerate() {
            section = section.child(named(("trust-step", step), text).text_sm());
            if let Some(code) = code {
                let copied = code.clone();
                section = section.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .child(
                            named(("trust-code", codes), code)
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_family(mono.clone()),
                        )
                        .child(
                            Button::new(("trust-copy", codes))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(t("Copy"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copied.clone(),
                                    ));
                                    this.wb.status = t("Copied the command").into();
                                    cx.notify();
                                })),
                        ),
                );
                codes += 1;
            }
        }
        section
            .child(div().text_sm().text_color(muted).child(t(
                "apitool's own requests trust it once the system does, or as the Extra CA bundle in Settings › Network (empty that field to take it back).",
            )))
            .child(
                div().child(
                    Button::new("capture-renew")
                        .small()
                        .label(t("Make a new CA"))
                        .tooltip(t(
                            "If its key may have got out. Every app that trusts the old one stops connecting until it trusts the new one.",
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.dialog = Some(Dialog::Confirm(Doomed::Ca));
                            this.capture_changed(window, cx);
                        })),
                ),
            )
    }

    /// The capture's rules, a row each, edited in place.
    fn rules_section(&self, cx: &mut Context<Self>) -> Div {
        let Some(view) = &self.wb.capture else {
            return div();
        };
        let rules = view.controls.rules.lock().unwrap().clone();
        let on = rules.iter().filter(|r| r.on).count();
        let open = self.capture_ui.rules_open;
        let head = Self::heading(
            "capture-rules",
            tf("Rules ({} on)", &[&on]),
            open,
            |this| this.capture_ui.rules_open = !this.capture_ui.rules_open,
            cx,
        );
        let mut section = div().flex().flex_col().gap_1().child(head);
        if !open {
            return section;
        }
        let this = cx.entity().downgrade();
        for (i, (rule, fields)) in rules.iter().zip(&self.capture_ui.rules).enumerate() {
            let kind = kind_of(&rule.act);
            let this = this.clone();
            let picker = Button::new(("rule-kind", i))
                .small()
                .dropdown_caret(true)
                .label(kinds()[kind].0)
                .dropdown_menu(move |mut menu, _, _| {
                    for (k, (label, act)) in kinds().into_iter().enumerate() {
                        let this = this.clone();
                        menu = menu.item(PopupMenuItem::new(label).checked(k == kind).on_click(
                            move |_, window, cx| {
                                let act = act.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.edit_rules(
                                        |rules| {
                                            if let Some(r) = rules.get_mut(i)
                                                && kind_of(&r.act) != k
                                            {
                                                r.act = act;
                                            }
                                        },
                                        window,
                                        cx,
                                    )
                                });
                            },
                        ));
                    }
                    menu
                });
            let input = |input: &Entity<InputState>, width: f32| {
                div().w(px(width)).child(Input::new(input).small())
            };
            let mut row = div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new(("rule-on", i))
                        .checked(rule.on)
                        .tooltip(t("On"))
                        .on_click(cx.listener(move |this, on: &bool, window, cx| {
                            let on = *on;
                            this.edit_rules(
                                |rules| {
                                    if let Some(r) = rules.get_mut(i) {
                                        r.on = on;
                                    }
                                },
                                window,
                                cx,
                            )
                        })),
                )
                .child(input(&fields.url, 220.))
                .child(picker);
            row = match &rule.act {
                Act::MapLocal(_) => row.child(input(&fields.a, 220.)).child(
                    Button::new(("rule-browse", i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::FolderOpen)
                        .tooltip(t("Choose a file"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.browse_rule_file(i, window, cx)
                        })),
                ),
                Act::MapRemote(_) => row.child(input(&fields.a, 220.)),
                Act::RequestHeader(..) | Act::ResponseHeader(..) => row
                    .child(input(&fields.a, 120.))
                    .child(input(&fields.b, 160.)),
                Act::Throttle { .. } => row
                    .child(
                        div()
                            .id(("rule-delay", i))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(t(
                                    "Held before going on",
                                ))
                                .build(window, cx)
                            })
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(input(&fields.a, 72.))
                            .child("ms"),
                    )
                    .child(
                        div()
                            .id(("rule-rate", i))
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(t(
                                    "The answer at most this fast; 0, as fast as it comes",
                                ))
                                .build(window, cx)
                            })
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(input(&fields.b, 88.))
                            .child("KiB/s"),
                    ),
                Act::Breakpoint { request, response } => {
                    let tick = |id: &'static str, label: &str, on: bool, response: bool| {
                        Checkbox::new((id, i))
                            .label(label.to_owned())
                            .checked(on)
                            .on_click(cx.listener(move |this, on: &bool, window, cx| {
                                let on = *on;
                                this.edit_rules(
                                    |rules| {
                                        if let Some(Act::Breakpoint {
                                            request,
                                            response: answer,
                                        }) = rules.get_mut(i).map(|r| &mut r.act)
                                        {
                                            match response {
                                                true => *answer = on,
                                                false => *request = on,
                                            }
                                        }
                                    },
                                    window,
                                    cx,
                                )
                            }))
                    };
                    row.child(tick("rule-request", t("Request"), *request, false))
                        .child(tick("rule-response", t("Response"), *response, true))
                }
            };
            row = row.child(
                Button::new(("rule-delete", i))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Delete)
                    .tooltip(t("Delete"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_rules(
                            |rules| {
                                if i < rules.len() {
                                    rules.remove(i);
                                }
                            },
                            window,
                            cx,
                        )
                    })),
            );
            section = section.child(row);
        }
        section.child(
            div().child(
                Button::new("rule-add")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .label(t("Add rule"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.edit_rules(
                            |rules| {
                                rules.push(Rule {
                                    on: true,
                                    url: String::new(),
                                    act: Act::MapLocal(String::new()),
                                })
                            },
                            window,
                            cx,
                        )
                    })),
            ),
        )
    }

    fn browse_rule_file(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                let _ = this.update_in(cx, |this, window, cx| {
                    this.wb.ws.picked(&path);
                    this.edit_rules(
                        |rules| {
                            if let Some(Act::MapLocal(file)) = rules.get_mut(ix).map(|r| &mut r.act)
                            {
                                *file = path;
                            }
                        },
                        window,
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    /// The exchange held at a breakpoint, as text to edit, to send on or drop.
    fn held_box(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let view = self.wb.capture.as_ref()?;
        let paused = view.controls.paused.lock().unwrap();
        let held = paused.first()?;
        let waiting = paused.len() - 1;
        let what = match held.response {
            false => t("Held at a breakpoint: the request"),
            true => t("Held at a breakpoint: the answer"),
        };
        let muted = cx.theme().muted_foreground;
        Some(
            div()
                .id("held")
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(theme::color(ORANGE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(dot(ORANGE))
                        .child(div().font_semibold().child(what))
                        .when(waiting > 0, |row| {
                            row.child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(tf("{} more waiting", &[&waiting])),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("held-abort")
                                .small()
                                .label(t("Abort"))
                                .tooltip(t("The app gets a 502 instead"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.wb.release_held(false);
                                    this.capture_changed(window, cx);
                                })),
                        )
                        .child(
                            Button::new("held-continue")
                                .primary()
                                .small()
                                .label(t("Continue"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.wb.release_held(true);
                                    this.capture_changed(window, cx);
                                })),
                        ),
                )
                .child(div().text_sm().text_color(muted).child(t(
                    "Edit it, then Continue: the first line, a header a line, a blank line, the body.",
                )))
                .child(
                    Textarea::new(&self.capture_ui.held)
                        .h(px(200.))
                        .font_family(cx.theme().mono_font_family.clone()),
                ),
        )
    }

    /// Flows or Connections, their filter, and the list.
    fn flows_section(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(view) = &self.wb.capture else {
            return div();
        };
        let muted = cx.theme().muted_foreground;
        let conns = view.conns_shown;
        let pick = |id: &'static str, label: &str, on: bool| {
            Button::new(id)
                .small()
                .label(label.to_owned())
                .selected(conns == on)
                .toggled(conns == on)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(view) = &mut this.wb.capture {
                        view.conns_shown = on;
                    }
                    this.capture_changed(window, cx);
                }))
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(pick("capture-flows", t("Flows"), false))
            .child(pick("capture-conns", t("Connections"), true).tooltip(t(
                "Every TCP and UDP connection the OS lists, by process: no proxy needed, no byte counts",
            )));
        let listed = view.conns.list.as_ref().and_then(|l| l.as_ref().ok());
        let count = match conns {
            true => tf("{} connections", &[&listed.map_or(0, Vec::len)]),
            false => tf("{} flows", &[&view.flows.with(<[_]>::len)]),
        };
        bar = bar.child(
            div()
                .flex_1()
                .min_w(px(86.))
                .truncate()
                .text_color(muted)
                .child(count),
        );
        if !conns {
            bar = bar
                .child(
                    Button::new("capture-clear")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip(t("Clear"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(view) = &this.wb.capture {
                                view.flows.clear();
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("capture-export")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::Upload))
                        .tooltip(t("Export as HAR…"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.ask_export_har(window, cx)),
                        ),
                );
        }
        bar = bar.child(
            div()
                .w(px(200.))
                .min_w(px(90.))
                .child(Input::new(&self.capture_ui.filter.input).small()),
        );
        let list = match conns {
            true => self.conns_list(cx),
            false => self.flow_list(cx),
        };
        div()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
            .gap_2()
            .child(bar)
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(list)
    }

    fn ask_export_har(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to = cx.prompt_for_new_path(&self.wb.downloads(), Some("capture.har"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(to))) = to.await {
                let _ = this.update(cx, |this, cx| {
                    this.wb.export_capture(&to);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The OS's connections, a row each, by process; a listener, with no other end, dimmed.
    fn conns_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &self.wb.capture else {
            return div().into_any_element();
        };
        let list = match &view.conns.list {
            None => return named("conns-loading", "…").into_any_element(),
            Some(Err(e)) => {
                return named("conns-error", e.clone())
                    .text_color(theme::color(RED))
                    .into_any_element();
            }
            Some(Ok(list)) => list,
        };
        let needle = view.filter.trim().to_lowercase();
        let lines: Vec<(String, bool)> = (list.iter())
            .filter(|c| {
                let fields = [&c.process, &c.proto, &c.local, &c.remote, &c.state];
                needle.is_empty()
                    || c.pid.to_string() == needle
                    || fields.iter().any(|f| f.to_lowercase().contains(&needle))
            })
            .map(|c| {
                let arrow = if c.remote.is_empty() { " " } else { "→" };
                let line = format!(
                    "{:<24.24} {:>6}  {:<3}  {:<28} {arrow} {:<28} {}",
                    c.process, c.pid, c.proto, c.local, c.remote, c.state
                );
                (line, c.remote.is_empty())
            })
            .collect();
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let count = lines.len();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when(cfg!(unix), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(t("Only your own processes show: the others' need root.")),
                )
            })
            .child(
                uniform_list("conns", count, move |range, _, _| {
                    range
                        .filter_map(|i| {
                            let (line, listener) = lines.get(i)?.clone();
                            Some(
                                named(("conn", i), line)
                                    .h(px(20.))
                                    .text_sm()
                                    .font_family(mono.clone())
                                    .truncate()
                                    .when(listener, |row| row.text_color(muted)),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .flex_1(),
            )
            .into_any_element()
    }

    /// The capture's flows, newest at the bottom as they come, and the one picked under
    /// them, whole.
    fn flow_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &mut self.wb.capture else {
            return div().into_any_element();
        };
        let needle = view.filter.trim().to_lowercase();
        let (hits, total, detail) = view.flows.with(|list| {
            let hits: Vec<_> = (list.iter())
                .filter(|f| {
                    needle.is_empty()
                        || f.url.to_lowercase().contains(&needle)
                        || flow_method(f).eq_ignore_ascii_case(&needle)
                })
                .map(|f| {
                    let (status, rgb) = match (f.status, &f.error) {
                        (_, Some(_)) => ("ERR".to_owned(), Some(RED)),
                        (Some(s), None) => (s.to_string(), Some(status_rgb(s))),
                        (None, None) => ("…".to_owned(), None),
                    };
                    let took = f
                        .elapsed
                        .map_or("…".to_owned(), |e| format!("{} ms", e.as_millis()));
                    let applied: Vec<_> = f.applied.iter().map(applied_text).collect();
                    FlowRow {
                        id: f.id,
                        at: clock(f.at, *UTC_OFFSET),
                        method: flow_method(f).to_owned(),
                        status,
                        rgb,
                        applied: applied.join("\n"),
                        took: format!("{took:>8} {:>9}", human_size(f.response.size as usize)),
                        url: f.url.clone(),
                    }
                })
                .collect();
            let detail = (view.picked)
                .and_then(|id| list.iter().find(|f| f.id == id))
                .map(|f| (flow_text(f, view.shown_as), f.tunnel(), captured_request(f)));
            (hits, list.len(), detail)
        });
        if detail.is_none() {
            view.picked = None;
        }
        let (picked, shown_as) = (view.picked, view.shown_as);
        let count = hits.len();
        if count > self.capture_ui.rows && self.capture_ui.flows.is_scrolled_to_end() != Some(false)
        {
            self.capture_ui.flows.scroll_to_bottom();
        }
        self.capture_ui.rows = count;
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let highlight = cx.theme().selection;
        let this = cx.entity().downgrade();
        let row_font = mono.clone();
        let list = match total {
            0 => named("flows-empty", t("Nothing captured yet."))
                .text_sm()
                .text_color(muted)
                .into_any_element(),
            _ => uniform_list("flows", count, move |range, _, _| {
                range
                    .filter_map(|i| {
                        let f = hits.get(i)?;
                        let id = f.id;
                        let this = this.clone();
                        // Room for it on every row, so the columns line up.
                        let mark = match f.applied.is_empty() {
                            true => dot_color(transparent_black()).into_any_element(),
                            false => {
                                let text = f.applied.clone();
                                dot_color(theme::color(ORANGE))
                                    .id(("flow-applied", i))
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(text.clone())
                                            .build(window, cx)
                                    })
                                    .into_any_element()
                            }
                        };
                        Some(
                            div()
                                .id(("flow-row", i))
                                .role(Role::Button)
                                .aria_label(f.url.clone())
                                .h(px(22.))
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_1()
                                .text_sm()
                                .font_family(row_font.clone())
                                .cursor_pointer()
                                .when(picked == Some(id), |row| row.bg(highlight))
                                .child(div().flex_none().text_color(muted).child(f.at.clone()))
                                .child(
                                    div()
                                        .w(px(64.))
                                        .flex_none()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(
                                            method_rgb(&f.method).map_or(muted, theme::color),
                                        )
                                        .child(f.method.clone()),
                                )
                                .child(
                                    div()
                                        .w(px(32.))
                                        .flex_none()
                                        .text_color(f.rgb.map_or(muted, theme::color))
                                        .child(f.status.clone()),
                                )
                                .child(mark)
                                .child(div().flex_none().text_color(muted).child(f.took.clone()))
                                .child(div().flex_1().min_w_0().truncate().child(f.url.clone()))
                                .on_click(move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        if let Some(view) = &mut this.wb.capture {
                                            view.picked = (view.picked != Some(id)).then_some(id);
                                        }
                                        cx.notify();
                                    });
                                })
                                .test_support(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .track_scroll(&self.capture_ui.flows)
            .flex_1()
            .min_h(px(60.))
            .into_any_element(),
        };
        let detail = detail.map(|(text, tunnel, request)| {
            let copied = text.clone();
            let views = [
                (BytesView::Auto, t("Auto"), t(
                    "gRPC and protobuf as their fields, text as it is, anything else as a hex dump",
                )),
                (BytesView::Text, t("Text"), t("How bodies and WebSocket messages show")),
                (BytesView::Hex, "Hex", t("How bodies and WebSocket messages show")),
                (BytesView::Base64, "Base64", t("How bodies and WebSocket messages show")),
            ];
            div()
                .h(px(260.))
                .flex_none()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .py_1()
                        .child(
                            Button::new("flow-open")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(Lucide::FilePlus))
                                .tooltip(match tunnel {
                                    false => t(
                                        "A new request from what was sent, its answer saved as an example",
                                    ),
                                    true => t("A tunnel has no request to open"),
                                })
                                .disabled(tunnel || request.is_none())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some((name, request)) = request.clone() {
                                        this.wb.open_captured(name, request);
                                    }
                                    this.capture_changed(window, cx);
                                })),
                        )
                        .child(
                            Button::new("flow-copy")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(t("Copy"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copied.clone(),
                                    ))
                                }),
                        )
                        .children(views.into_iter().enumerate().map(|(i, (as_, label, hint))| {
                            Button::new(("flow-view", i))
                                .ghost()
                                .xsmall()
                                .label(label)
                                .tooltip(hint)
                                .selected(shown_as == as_)
                                .toggled(shown_as == as_)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(view) = &mut this.wb.capture {
                                        view.shown_as = as_;
                                    }
                                    cx.notify();
                                }))
                        }))
                        .child(div().flex_1())
                        .child(
                            Button::new("flow-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip(t("Close"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(view) = &mut this.wb.capture {
                                        view.picked = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("flow-detail")
                        .flex_1()
                        .overflow_y_scroll()
                        .child(named("flow-text", text).text_sm().font_family(mono.clone())),
                )
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list)
            .children(detail)
            .into_any_element()
    }

    /// Asks before making a new CA: apps that trust the old one stop connecting.
    pub(crate) fn ca_card(&self, cx: &mut Context<Self>) -> Div {
        Self::card(cx)
            .child(div().font_semibold().child(t("Make a new CA")))
            .child(div().text_sm().child(t(
                "Every app that trusts the current CA stops connecting through the capture until it trusts the new one. Make a new one?",
            )))
            .child(Self::buttons(
                Button::new("ca-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.dialog = None;
                        this.capture_changed(window, cx);
                    })),
                [Button::new("ca-replace")
                    .danger()
                    .label(t("Replace the CA"))
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_doomed(window, cx)))],
            ))
    }
}

/// What a flow's row shows, taken out under the flows' lock.
struct FlowRow {
    id: u64,
    at: String,
    method: String,
    status: String,
    rgb: Option<apitool_core::workbench::palette::Rgb>,
    applied: String,
    took: String,
    url: String,
}

fn dot(rgb: apitool_core::workbench::palette::Rgb) -> Div {
    dot_color(theme::color(rgb))
}

fn dot_color(color: Hsla) -> Div {
    div().size(px(8.)).flex_none().rounded_full().bg(color)
}
