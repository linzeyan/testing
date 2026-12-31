use std::collections::HashMap;
use std::rc::Rc;

use apitool_core::i18n::{t, tf};
use apitool_core::model::{self, HttpVersion, Inherited, Mqtt, Nats, Request, Settings};
use apitool_core::net;
use apitool_core::workbench::forms::{self, SettingMark, SettingRows};
use apitool_core::workbench::palette::{ORANGE, RED, Rgb};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

pub enum SettingsEvent {
    Changed,
    /// The credentials file was chosen; `Changed` follows.
    Picked(String),
    /// Reset was pressed: the request's Settings go back to a new one's.
    Reset,
}

type Pick = Rc<dyn Fn(&mut SettingsForm, usize)>;

/// What a text field edits, and how it reads 0.
#[derive(Clone, Copy)]
enum Num {
    /// 0 is a default the field says in grey.
    Default(u64),
    Plain(u64, u64),
}

/// A request's Settings tab: how it connects, each kind getting the rows its client
/// uses; MQTT, NATS and Socket.IO add their protocol's own above them. The egui
/// edition's `settings_editor`, `connection_rows` and the kinds' `*_settings`.
pub struct SettingsForm {
    salt: SharedString,
    method: String,
    /// What the request sets; the rows show these over the inherited ones.
    pub own: Settings,
    inherited: Inherited,
    pub mqtt: Mqtt,
    pub nats: Nats,
    timeout_secs: u64,
    unchanged: bool,
    inputs: HashMap<&'static str, Entity<InputState>>,
    /// Number fields holding what isn't one they take, and what to type instead.
    errors: HashMap<&'static str, String>,
    import_paths: Option<Entity<TextareaState>>,
    quiet: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsForm {}

impl SettingsForm {
    pub fn new(salt: impl Into<SharedString>) -> Self {
        Self {
            salt: salt.into(),
            method: String::new(),
            own: Settings::default(),
            inherited: Inherited::default(),
            mqtt: Mqtt::default(),
            nats: Nats::default(),
            timeout_secs: 0,
            unchanged: true,
            inputs: HashMap::new(),
            errors: HashMap::new(),
            import_paths: None,
            quiet: false,
            _subscriptions: Vec::new(),
        }
    }

    pub fn set(
        &mut self,
        d: &Request,
        timeout_secs: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unchanged = d.settings_unchanged();
        let same = self.method == d.method
            && self.unchanged == unchanged
            && self.own == d.settings
            && self.inherited == d.inherited
            && (self.mqtt == d.mqtt && self.nats == d.nats)
            && self.timeout_secs == timeout_secs;
        if same {
            return;
        }
        self.method = d.method.clone();
        (self.own, self.inherited) = (d.settings.clone(), d.inherited.clone());
        (self.mqtt, self.nats) = (d.mqtt.clone(), d.nats.clone());
        self.timeout_secs = timeout_secs;
        self.unchanged = unchanged;
        self.refresh(window, cx);
        cx.notify();
    }

    fn effect(&self) -> Settings {
        self.own.in_effect(&self.inherited.settings)
    }

    /// Changes the settings in effect: what changed is set here.
    fn edit(&mut self, f: impl FnOnce(&mut Settings)) {
        let before = self.effect();
        let mut edited = before.clone();
        f(&mut edited);
        self.own
            .keep_edits(&before, &edited, &self.inherited.settings);
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(window, cx);
        cx.emit(SettingsEvent::Changed);
        cx.notify();
    }

    pub fn creds_picked(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(|s| s.nats_creds = path.clone());
        cx.emit(SettingsEvent::Picked(path));
        self.changed(window, cx);
    }

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.salt).into()
    }

    /// A row's id, for tests to find which rows a kind has.
    pub fn row_id(salt: &str, key: &str) -> SharedString {
        format!("{salt}-row-{key}").into()
    }

    #[cfg(test)]
    pub fn field_id(&self, key: &str) -> Option<EntityId> {
        match key {
            "import_paths" => self.import_paths.as_ref().map(|i| i.entity_id()),
            key => self.inputs.get(key).map(|i| i.entity_id()),
        }
    }

    #[cfg(test)]
    pub fn error(&self, key: &str) -> Option<String> {
        self.errors.get(key).cloned()
    }

    fn number(key: &str) -> Option<Num> {
        Some(match key {
            "timeout_ms" => Num::Default(3_600_000),
            "reconnect_attempts" => Num::Plain(1, model::RECONNECT_MAX.into()),
            "reconnect_interval_ms" => Num::Default(600_000),
            "ping_interval_ms" => Num::Default(3_600_000),
            "pong_timeout_ms" => Num::Default(3_600_000),
            "max_message_mb" => Num::Default(256),
            "max_redirects" => Num::Plain(1, 50),
            "keep_alive" => Num::Plain(0, 3600),
            "will_expiry" => Num::Plain(0, u32::MAX.into()),
            _ => return None,
        })
    }

    /// The number a field edits, as the model has it.
    fn number_of(&self, key: &str) -> Option<u64> {
        let s = self.effect();
        Some(match key {
            "timeout_ms" => s.timeout_ms,
            "reconnect_attempts" => s.reconnect_attempts.into(),
            "reconnect_interval_ms" => s.reconnect_interval_ms.into(),
            "ping_interval_ms" => s.ping_interval_ms.into(),
            "pong_timeout_ms" => s.pong_timeout_ms.into(),
            "max_message_mb" => s.max_message_mb.into(),
            "max_redirects" => s.max_redirects.into(),
            "keep_alive" => s.mqtt_keep_alive_secs.into(),
            "will_expiry" => self.mqtt.will_expiry_secs.into(),
            _ => return None,
        })
    }

    /// The number typed in field `key`; None when it isn't one the field takes.
    fn parse(key: &str, text: &str) -> Option<u64> {
        let (min, max) = Self::range(key)?;
        match (text.trim(), Self::number(key)?) {
            ("", Num::Default(_)) => Some(0),
            (t, _) => t.parse::<u64>().ok().filter(|n| (min..=max).contains(n)),
        }
    }

    fn unit(key: &str) -> &'static str {
        match key {
            "timeout_ms" | "reconnect_interval_ms" | "ping_interval_ms" | "pong_timeout_ms" => "ms",
            "max_message_mb" => "MB",
            "keep_alive" | "will_expiry" => "s",
            _ => "",
        }
    }

    fn range(key: &str) -> Option<(u64, u64)> {
        Some(match Self::number(key)? {
            Num::Default(max) => (0, max),
            Num::Plain(min, max) => (min, max),
        })
    }

    /// What a field shows of the model.
    fn text_of(&self, key: &str) -> String {
        if let Some(n) = self.number_of(key) {
            return match (Self::number(key), n) {
                (Some(Num::Default(_)), 0) => String::new(),
                _ => n.to_string(),
            };
        }
        match key {
            "tls_server_name" => self.effect().tls_server_name,
            "client_id" => self.mqtt.client_id.clone(),
            "will_topic" => self.mqtt.will_topic.clone(),
            "will_payload" => self.mqtt.will_payload.clone(),
            "will_content_type" => self.mqtt.will_content_type.clone(),
            "sio_path" => self.effect().sio_path,
            "nats_name" => self.effect().nats_name,
            "nats_creds" => self.effect().nats_creds,
            "nats_nkey" => self.nats.nkey.clone(),
            _ => String::new(),
        }
    }

    /// Takes what was typed in a field into the model; false when it isn't a value.
    fn apply(&mut self, key: &str, text: &str) -> bool {
        if Self::number(key).is_some() {
            let Some(n) = Self::parse(key, text) else {
                return false;
            };
            let small = u32::try_from(n).unwrap_or(u32::MAX);
            match key {
                "timeout_ms" => self.edit(|s| s.timeout_ms = n),
                "reconnect_attempts" => self.edit(|s| s.reconnect_attempts = small),
                "reconnect_interval_ms" => self.edit(|s| s.reconnect_interval_ms = small),
                "ping_interval_ms" => self.edit(|s| s.ping_interval_ms = small),
                "pong_timeout_ms" => self.edit(|s| s.pong_timeout_ms = small),
                "max_message_mb" => self.edit(|s| s.max_message_mb = small),
                "max_redirects" => self.edit(|s| s.max_redirects = small),
                "keep_alive" => self.edit(|s| s.mqtt_keep_alive_secs = n as u16),
                _ => self.mqtt.will_expiry_secs = small,
            }
            return true;
        }
        let text = text.to_owned();
        match key {
            "tls_server_name" => self.edit(|s| s.tls_server_name = text),
            "client_id" => self.mqtt.client_id = text,
            "will_topic" => self.mqtt.will_topic = text,
            "will_payload" => self.mqtt.will_payload = text,
            "will_content_type" => self.mqtt.will_content_type = text,
            "sio_path" => self.edit(|s| s.sio_path = text),
            "nats_name" => self.edit(|s| s.nats_name = text),
            "nats_creds" => self.edit(|s| s.nats_creds = text),
            "nats_nkey" => self.nats.nkey = text,
            _ => return false,
        }
        true
    }

    /// Puts the model into the fields that show something else.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quiet = true;
        for (key, input) in &self.inputs {
            let want = self.text_of(key);
            let has = input.read(cx).value().to_string();
            // A number typed differently ("05") is left as typed.
            let same = match self.number_of(key) {
                Some(n) => Self::parse(key, &has) == Some(n),
                None => has == want,
            };
            if !same {
                self.errors.remove(key);
                input.update(cx, |i, cx| i.set_value(want, window, cx));
            }
        }
        if let Some(paths) = &self.import_paths {
            let want = self.effect().import_paths.join("\n");
            if paths.read(cx).value().as_ref() != want {
                paths.update(cx, |p, cx| p.set_value(want, window, cx));
            }
        }
        self.quiet = false;
    }

    fn input(
        &mut self,
        key: &'static str,
        hint: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = self.inputs.get(key) {
            return input.clone();
        }
        let (text, hint) = (self.text_of(key), hint.to_owned());
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .masked(masked)
                .default_value(text)
        });
        let sub = cx.subscribe_in(&input, window, move |this, input, e, _, cx| {
            if this.quiet || !matches!(e, InputEvent::Change) {
                return;
            }
            let text = input.read(cx).value().to_string();
            if this.apply(key, &text) {
                this.errors.remove(key);
                cx.emit(SettingsEvent::Changed);
            } else if let Some((min, max)) = Self::range(key) {
                let error = forms::number_error(&text, min, max).unwrap_or_default();
                this.errors.insert(key, error);
            }
            cx.notify();
        });
        self._subscriptions.push(sub);
        self.inputs.insert(key, input.clone());
        input
    }

    fn import_paths(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(paths) = &self.import_paths {
            return paths.clone();
        }
        let text = self.effect().import_paths.join("\n");
        let paths = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t("A folder a line"))
                .default_value(text)
        });
        let sub = cx.subscribe_in(&paths, window, |this, paths, e, _, cx| {
            if this.quiet || !matches!(e, InputEvent::Change) {
                return;
            }
            // Split on every line end, the last one too: a line just begun stays to type in.
            let text = paths.read(cx).value().to_string();
            let list = match text.is_empty() {
                true => Vec::new(),
                false => text.split('\n').map(str::to_owned).collect(),
            };
            this.edit(|s| s.import_paths = list);
            cx.emit(SettingsEvent::Changed);
            cx.notify();
        });
        self._subscriptions.push(sub);
        self.import_paths = Some(paths.clone());
        paths
    }

    #[allow(clippy::too_many_arguments)]
    fn field(
        &mut self,
        key: &'static str,
        hint: &str,
        suffix: &str,
        disabled: bool,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Input {
        let input = self.input(key, hint, masked, window, cx);
        Input::new(&input)
            .small()
            .disabled(disabled)
            .when(masked, |i| i.mask_toggle())
            .when(!suffix.is_empty(), |i| {
                i.suffix(div().text_xs().child(suffix.to_owned()))
            })
    }

    /// A row's name, with where its value comes from after it.
    fn label(&self, text: &str, fields: &'static [&'static str], cx: &mut Context<Self>) -> Div {
        let mark = match forms::setting_mark(&self.own, &self.inherited, fields) {
            SettingMark::Here(back) => Some(
                Button::new(self.id(&format!("unset-{}", fields[0])))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Undo2)
                    .tooltip(back)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        for f in fields {
                            this.own.unset(f);
                        }
                        this.changed(window, cx);
                    }))
                    .into_any_element(),
            ),
            SettingMark::From(from) => Some(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(from)
                    .into_any_element(),
            ),
            SettingMark::None => None,
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .text_sm()
            .child(text.to_owned())
            .children(mark)
    }

    fn row(
        &self,
        key: &str,
        label: Div,
        control: impl IntoElement,
        hint: AnyElement,
    ) -> Stateful<Div> {
        div()
            .id(Self::row_id(&self.salt, key))
            .flex()
            .flex_wrap()
            .items_start()
            .gap_x_4()
            .gap_y_1()
            .child(div().w(px(220.)).min_w(px(100.)).pt_1().child(label))
            .child(div().w(px(260.)).flex_none().child(control))
            .child(div().flex_1().min_w(px(200.)).pt_1().child(hint))
    }

    fn hint(text: &str, cx: &App) -> AnyElement {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text.to_owned())
            .into_any_element()
    }

    /// A number field's hint: `about`, then what it takes, or in its place what's wrong
    /// with what was typed, so the rows below don't move.
    fn number_hint(&self, key: &str, about: Option<&str>, cx: &App) -> AnyElement {
        let Some((min, max)) = Self::range(key) else {
            return div().into_any_element();
        };
        let last = match self.errors.get(key) {
            Some(error) => Self::warn(error.clone(), RED),
            None => div()
                .child(forms::number_range(min, max, Self::unit(key)))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(about.map(str::to_owned))
            .child(last)
            .into_any_element()
    }

    fn warn(text: impl Into<SharedString>, rgb: Rgb) -> AnyElement {
        div()
            .text_xs()
            .text_color(theme::color(rgb))
            .child(text.into())
            .into_any_element()
    }

    fn check(
        &self,
        id: &str,
        on: bool,
        disabled: bool,
        set: fn(&mut SettingsForm, bool),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(self.id(id))
            .checked(on)
            .disabled(disabled)
            .on_click(cx.listener(move |this, on: &bool, window, cx| {
                set(this, *on);
                this.changed(window, cx);
            }))
    }

    fn picker(
        &self,
        id: &str,
        shown: &str,
        items: Vec<(String, bool)>,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.picker_with(id, shown, items, pick, |b| b, cx)
    }

    fn picker_with<F: FnOnce(Button) -> Button>(
        &self,
        id: &str,
        shown: &str,
        items: Vec<(String, bool)>,
        pick: Pick,
        style: F,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<F> {
        let this = cx.entity().downgrade();
        style(Button::new(self.id(id)))
            .outline()
            .small()
            .dropdown_caret(true)
            .label(shown.to_owned())
            .dropdown_menu(move |mut menu, _, _| {
                for (ix, (label, checked)) in items.iter().enumerate() {
                    let (this, pick) = (this.clone(), pick.clone());
                    let item = PopupMenuItem::new(label.clone())
                        .checked(*checked)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                pick(this, ix);
                                this.changed(window, cx);
                            });
                        });
                    menu = menu.item(item);
                }
                menu
            })
    }

    fn connection_rows(
        &mut self,
        rows: &mut Vec<Stateful<Div>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let method = self.method.clone();
        let kinds = SettingRows::of(&method);
        let SettingRows {
            all,
            http,
            sse,
            ws,
            grpc,
            mqtt,
            nats,
        } = kinds;
        let s = self.effect();
        let hint = |text: &str, cx: &App| Self::hint(text, cx);
        if http || sse {
            let name = |v: HttpVersion| match v {
                HttpVersion::Auto => t("Auto"),
                HttpVersion::Http1 => "HTTP/1.1",
                HttpVersion::Http2 => "HTTP/2",
            };
            let versions = [HttpVersion::Auto, HttpVersion::Http1, HttpVersion::Http2];
            let items = (versions.iter())
                .map(|v| (name(*v).to_owned(), *v == s.http_version))
                .collect();
            let pick: Pick = Rc::new(move |this, ix| this.edit(|s| s.http_version = versions[ix]));
            let picker = self.picker("http-version", name(s.http_version), items, pick, cx);
            let label = self.label(t("HTTP version"), &["http_version"], cx);
            let h = hint(t("Auto uses HTTP/2 when an https server offers it"), cx);
            rows.push(self.row("http-version", label, picker, h));

            let check = self
                .check(
                    "follow-redirects",
                    s.follow_redirects,
                    false,
                    |this, on| this.edit(|s| s.follow_redirects = on),
                    cx,
                )
                .accessibility_label(t("Follow redirects"));
            let label = self.label(t("Follow redirects"), &["follow_redirects"], cx);
            let h = hint(t("Off shows the 3xx response itself"), cx);
            rows.push(self.row("follow-redirects", label, check, h));

            let field = self.field(
                "max_redirects",
                "",
                "",
                !s.follow_redirects,
                false,
                window,
                cx,
            );
            let label = self.label(t("Maximum redirects"), &["max_redirects"], cx);
            let h = self.number_hint("max_redirects", None, cx);
            rows.push(self.row("max-redirects", label, field, h));
        }

        // apitool follows these redirects itself (`http::follow`), which a stream doesn't.
        if http {
            let off = !s.follow_redirects;
            let check = self
                .check(
                    "follow-method",
                    s.follow_original_method,
                    off,
                    |this, on| this.edit(|s| s.follow_original_method = on),
                    cx,
                )
                .accessibility_label(t("Follow original HTTP method"));
            let label = self.label(
                t("Follow original HTTP method"),
                &["follow_original_method"],
                cx,
            );
            let h = hint(t("Keep the method and body on a 301, 302 or 303"), cx);
            rows.push(self.row("follow-method", label, check, h));

            let check = self
                .check(
                    "follow-auth",
                    s.follow_auth_header,
                    off,
                    |this, on| this.edit(|s| s.follow_auth_header = on),
                    cx,
                )
                .accessibility_label(t("Follow Authorization header"));
            let label = self.label(
                t("Follow Authorization header"),
                &["follow_auth_header"],
                cx,
            );
            let h = hint(t("Keep it when a redirect goes to another host"), cx);
            rows.push(self.row("follow-auth", label, check, h));

            let check = self
                .check(
                    "remove-referer",
                    s.remove_referer,
                    off,
                    |this, on| this.edit(|s| s.remove_referer = on),
                    cx,
                )
                .accessibility_label(t("Remove referer header on redirect"));
            let label = self.label(
                t("Remove referer header on redirect"),
                &["remove_referer"],
                cx,
            );
            let h = hint(t("Don't tell the next host which URL redirected"), cx);
            rows.push(self.row("remove-referer", label, check, h));
        }

        let check = self
            .check(
                "verify-tls",
                s.verify_tls,
                false,
                |this, on| this.edit(|s| s.verify_tls = on),
                cx,
            )
            .accessibility_label(t("Verify TLS certificate"));
        let label = self.label(t("Verify TLS certificate"), &["verify_tls"], cx);
        let h = match (s.verify_tls, all) {
            (true, true) => hint(
                t("Off accepts any certificate, for every request below"),
                cx,
            ),
            (true, false) => hint(t("Off accepts any certificate, for this request only"), cx),
            (false, _) => Self::warn(t("Any server certificate is accepted"), RED),
        };
        rows.push(self.row("verify-tls", label, check, h));

        if http || sse || ws {
            let check = self
                .check(
                    "cookies",
                    s.cookies,
                    false,
                    |this, on| this.edit(|s| s.cookies = on),
                    cx,
                )
                .accessibility_label(t("Cookie jar"));
            let label = self.label(t("Cookie jar"), &["cookies"], cx);
            let h = hint(
                t("Send stored cookies and keep the ones the server sets"),
                cx,
            );
            rows.push(self.row("cookies", label, check, h));
        }

        let (name, about) = SettingRows::timeout(&method);
        let default = kinds.timeout_default(self.timeout_secs);
        let field = self.field("timeout_ms", &default, "ms", false, false, window, cx);
        let label = self.label(name, &["timeout_ms"], cx);
        let h = self.number_hint("timeout_ms", Some(about), cx);
        rows.push(self.row("timeout", label, field, h));

        if SettingRows::pings(&method) {
            let field = self.field("ping_interval_ms", t("Off"), "ms", false, false, window, cx);
            let label = self.label(t("Ping interval"), &["ping_interval_ms"], cx);
            let about = t("A Ping this often, to find a connection that dropped without a word");
            let h = self.number_hint("ping_interval_ms", Some(about), cx);
            rows.push(self.row("ping-interval", label, field, h));

            let off = s.ping_interval_ms == 0;
            let same = t("Same as ping interval");
            let field = self.field("pong_timeout_ms", same, "ms", off, false, window, cx);
            let label = self.label(t("Pong timeout"), &["pong_timeout_ms"], cx);
            let about = t("A connection whose Pong takes longer has dropped");
            let h = self.number_hint("pong_timeout_ms", Some(about), cx);
            rows.push(self.row("pong-timeout", label, field, h));
        }

        // A connection that stays open, which a request/response or a gRPC call doesn't.
        if ws || sse || mqtt {
            let choices = forms::reconnect_choices();
            let (attempts, at) = (
                s.reconnect_attempts,
                forms::reconnect_choice(s.reconnect_attempts),
            );
            let items = (choices.iter().enumerate())
                .map(|(ix, (name, _))| (name.to_string(), ix == at))
                .collect();
            let pick: Pick = Rc::new(move |this, ix| {
                let n = match ix == at {
                    true => attempts,
                    false => choices[ix].1,
                };
                this.edit(|s| s.reconnect_attempts = n)
            });
            let picker = self.picker("reconnect", choices[at].0, items, pick, cx);
            let limited = at == 1;
            let count = limited.then(|| {
                let field = self.field(
                    "reconnect_attempts",
                    "",
                    t("times"),
                    false,
                    false,
                    window,
                    cx,
                );
                div().w(px(110.)).child(field)
            });
            let control = div()
                .flex()
                .items_center()
                .gap_2()
                .child(picker)
                .children(count);
            let label = self.label(t("Reconnection attempts"), &["reconnect_attempts"], cx);
            let about = t("In a row, when the connection ends without Disconnect");
            let h = match limited {
                true => self.number_hint("reconnect_attempts", Some(about), cx),
                false => hint(about, cx),
            };
            rows.push(self.row("reconnect-attempts", label, control, h));

            let default = tf("Default ({} s)", &[&(model::RECONNECT_EVERY_MS / 1000)]);
            let off = s.reconnect_attempts == 0;
            let field = self.field(
                "reconnect_interval_ms",
                &default,
                "ms",
                off,
                false,
                window,
                cx,
            );
            let label = self.label(t("Reconnection interval"), &["reconnect_interval_ms"], cx);
            let h = self.number_hint("reconnect_interval_ms", None, cx);
            rows.push(self.row("reconnect-interval", label, field, h));

            let on = s.reconnect_backoff;
            let set = |this: &mut Self, on| this.edit(|s| s.reconnect_backoff = on);
            let field = self.check("reconnect-backoff", on, off, set, cx);
            let label = self.label(t("Back off with jitter"), &["reconnect_backoff"], cx);
            let h = hint(&forms::backoff_hint(&s), cx);
            rows.push(self.row("reconnect-backoff", label, field, h));
        }

        // MQTT's TLS is the network settings' as they are.
        if http || sse || ws || grpc {
            // Rarely needed, so below the ones that are.
            let boxes = div()
                .flex()
                .gap_3()
                .child(
                    self.check(
                        "tls12",
                        s.disable_tls12,
                        false,
                        |this, on| this.edit(|s| s.disable_tls12 = on),
                        cx,
                    )
                    .label("TLS 1.2"),
                )
                .child(
                    self.check(
                        "tls13",
                        s.disable_tls13,
                        false,
                        |this, on| this.edit(|s| s.disable_tls13 = on),
                        cx,
                    )
                    .label("TLS 1.3"),
                );
            let why = t(
                "apitool's TLS (rustls) has only TLS 1.2 and 1.3: SSL, TLS 1.0 and 1.1 are never offered and can't be turned on.",
            );
            let label = self
                .label(
                    t("Disabled TLS versions"),
                    &["disable_tls12", "disable_tls13"],
                    cx,
                )
                .id(self.id("tls-versions-label"))
                .tooltip(move |window, cx| Tooltip::new(why).build(window, cx));
            let h = match s.disable_tls12 && s.disable_tls13 {
                true => Self::warn(t("No TLS version is left: https requests fail"), RED),
                false => hint(t("Only for servers that mishandle one of them"), cx),
            };
            let row = div()
                .id(Self::row_id(&self.salt, "tls-versions"))
                .flex()
                .items_start()
                .gap_4()
                .child(div().w(px(220.)).flex_none().pt_1().child(label))
                .child(div().w(px(260.)).flex_none().child(boxes))
                .child(div().flex_1().min_w_0().pt_1().child(h));
            rows.push(row);

            let picker = self.cipher_picker(&s.ciphers, cx);
            let label = self.label(t("Cipher suites"), &["ciphers"], cx);
            let unknown: Vec<&str> = (s.ciphers.iter())
                .filter(|c| net::cipher(c).is_none())
                .map(String::as_str)
                .collect();
            let h = match unknown.is_empty() {
                true => hint(
                    t("Offered in the order checked; none checked offers all"),
                    cx,
                ),
                false => Self::warn(
                    tf("Not available here, skipped: {}", &[&unknown.join(", ")]),
                    ORANGE,
                ),
            };
            rows.push(self.row("ciphers", label, picker, h));
        }

        // HTTP/2 headers can't be malformed the way HTTP/1.1's can.
        if http || sse || ws {
            let check = self
                .check(
                    "strict",
                    !s.insecure_parser,
                    false,
                    |this, on| this.edit(|s| s.insecure_parser = !on),
                    cx,
                )
                .accessibility_label(t("Enable strict HTTP parser"));
            let label = self.label(t("Enable strict HTTP parser"), &["insecure_parser"], cx);
            let h = hint(t("Off accepts responses with malformed headers"), cx);
            rows.push(self.row("strict-parser", label, check, h));
        }

        if ws || grpc || (mqtt && !nats) {
            let default = kinds.max_message_default(&method);
            let field = self.field("max_message_mb", &default, "MB", false, false, window, cx);
            let label = self.label(t("Maximum message size"), &["max_message_mb"], cx);
            let about = t("A larger message received is an error");
            let h = self.number_hint("max_message_mb", Some(about), cx);
            rows.push(self.row("max-message", label, field, h));
        }

        if grpc {
            let check = self
                .check(
                    "include-defaults",
                    s.include_defaults,
                    false,
                    |this, on| this.edit(|s| s.include_defaults = on),
                    cx,
                )
                .accessibility_label(t("Include default values"));
            let label = self.label(t("Include default values"), &["include_defaults"], cx);
            let h = hint(
                t("Show the fields proto3 leaves out at 0, \"\" or false"),
                cx,
            );
            rows.push(self.row("include-defaults", label, check, h));

            let field = self.field(
                "tls_server_name",
                t("The URL's host"),
                "",
                false,
                false,
                window,
                cx,
            );
            let label = self.label(t("TLS server name"), &["tls_server_name"], cx);
            let h = hint(
                t(
                    "https only: TLS and :authority use this name, as grpcurl's -authority, while the call still goes to the URL's address",
                ),
                cx,
            );
            rows.push(self.row("tls-server-name", label, field, h));

            let paths = self.import_paths(window, cx);
            let label = self.label(t("Import paths"), &["import_paths"], cx);
            let h = hint(
                t(
                    "Where the .proto's imports are looked for, after its own folder and the workspace",
                ),
                cx,
            );
            rows.push(self.row("import-paths", label, Textarea::new(&paths).h(px(64.)), h));
        }
    }

    /// The suites apitool has, checked in the order they're offered: checking one adds it
    /// at the end. Names it doesn't have (from an import) are listed checked, to be removed.
    fn cipher_picker(
        &self,
        ciphers: &[String],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shown = match ciphers.len() {
            0 => t("All").to_owned(),
            n => tf("{} chosen", &[&n]),
        };
        let canonical = |c: &str| net::cipher(c).map(|c| c.0);
        let mut items: Vec<(String, bool)> = (net::ciphers())
            .map(|(name, _)| {
                let on = ciphers.iter().any(|c| canonical(c) == Some(name));
                (name.to_owned(), on)
            })
            .collect();
        let known = items.len();
        let unknown: Vec<String> = (ciphers.iter())
            .filter(|c| canonical(c).is_none())
            .cloned()
            .collect();
        items.extend(unknown.iter().map(|c| (c.clone(), true)));
        let pick: Pick = Rc::new(move |this, ix| {
            let mut list = this.effect().ciphers;
            match net::ciphers().nth(ix) {
                Some((name, _)) if ix < known => {
                    let on = list.iter().any(|c| canonical(c) == Some(name));
                    match on {
                        true => list.retain(|c| canonical(c) != Some(name)),
                        false => list.push(name.to_owned()),
                    }
                }
                _ => {
                    if let Some(gone) = unknown.get(ix - known) {
                        list.retain(|c| c != gone);
                    }
                }
            }
            this.edit(|s| s.ciphers = list);
        });
        // The order the list can't show.
        let order = ciphers.join("\n");
        let style = move |b: Button| match order.is_empty() {
            true => b,
            false => b.tooltip(order),
        };
        self.picker_with("ciphers", &shown, items, pick, style, cx)
    }

    fn heading(&self, rows: &mut Vec<Stateful<Div>>, name: &str) {
        let key = format!("heading-{}", name.to_lowercase());
        rows.push(
            div()
                .pt_2()
                .text_sm()
                .font_semibold()
                .id(Self::row_id(&self.salt, &key))
                .child(name.to_owned()),
        );
    }

    /// MQTT's, Socket.IO's and NATS's rows a folder can set too; "*" has all three, each
    /// under its name.
    fn protocol_rows(
        &mut self,
        rows: &mut Vec<Stateful<Div>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let method = self.method.clone();
        let all = method == "*";
        let s = self.effect();
        let hint = |text: &str, cx: &App| Self::hint(text, cx);
        if all || method == "MQTT" {
            if all {
                self.heading(rows, "MQTT");
            }
            let versions = [(false, "3.1.1"), (true, "5.0")];
            let items = (versions.iter())
                .map(|(v, l)| (l.to_string(), *v == s.mqtt_v5))
                .collect();
            let pick: Pick = Rc::new(move |this, ix| this.edit(|s| s.mqtt_v5 = versions[ix].0));
            let shown = if s.mqtt_v5 { "5.0" } else { "3.1.1" };
            let picker = self.picker("mqtt-version", shown, items, pick, cx);
            let label = self.label(t("Version"), &["mqtt_v5"], cx);
            let h = hint(
                t("5.0 says why a broker refuses or hangs up, and has user properties"),
                cx,
            );
            rows.push(self.row("mqtt-version", label, picker, h));

            let field = self.field("keep_alive", "", "s", false, false, window, cx);
            let label = self.label(t("Keep alive"), &["mqtt_keep_alive_secs"], cx);
            let h = self.number_hint("keep_alive", Some(t("0 sends no pings")), cx);
            rows.push(self.row("keep-alive", label, field, h));

            let check = self
                .check(
                    "clean-session",
                    s.mqtt_clean_session,
                    false,
                    |this, on| this.edit(|s| s.mqtt_clean_session = on),
                    cx,
                )
                .accessibility_label(t("Clean session"));
            let label = self.label(t("Clean session"), &["mqtt_clean_session"], cx);
            let h = hint(
                t("Off: the broker keeps subscriptions and queued messages for this client ID"),
                cx,
            );
            rows.push(self.row("clean-session", label, check, h));
        }
        if all || method == "SOCKETIO" {
            if all {
                self.heading(rows, "Socket.IO");
            }
            let field = self.field("sio_path", "/socket.io/", "", false, false, window, cx);
            let label = self.label(t("Handshake path"), &["sio_path"], cx);
            let h = hint(
                t("Where the server mounts Socket.IO; the URL's path is still the namespace"),
                cx,
            );
            rows.push(self.row("handshake-path", label, field, h));

            // v3 and v4 clients speak the same protocol (Engine.IO 4, Socket.IO 5).
            let v2 = s.sio_v2;
            let versions = [(false, "v3, v4"), (true, "v2")];
            let items = (versions.iter())
                .map(|(v, l)| (l.to_string(), *v == v2))
                .collect();
            let pick: Pick = Rc::new(move |this, ix| this.edit(|s| s.sio_v2 = versions[ix].0));
            let picker = self.picker(
                "sio-version",
                if v2 { "v2" } else { "v3, v4" },
                items,
                pick,
                cx,
            );
            let label = self.label(t("Client version"), &["sio_v2"], cx);
            let h = hint(
                match v2 {
                    true => t("Socket.IO 2.x servers"),
                    false => t("Socket.IO 3.x and 4.x servers"),
                },
                cx,
            );
            rows.push(self.row("client-version", label, picker, h));
        }
        if all || method == "NATS" {
            if all {
                self.heading(rows, "NATS");
            }
            let field = self.field("nats_name", "apitool", "", false, false, window, cx);
            let label = self.label(t("Connection name"), &["nats_name"], cx);
            let h = hint(t("How the server's monitoring lists this client"), cx);
            rows.push(self.row("connection-name", label, field, h));

            let field = self.field(
                "nats_creds",
                "~/.nkeys/creds/user.creds",
                "",
                false,
                false,
                window,
                cx,
            );
            let browse = Button::new(self.id("creds-browse"))
                .ghost()
                .small()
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
                        let Some(path) = paths.first() else { return };
                        let path = path.display().to_string();
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.creds_picked(path, window, cx);
                        });
                    })
                    .detach();
                }));
            let creds = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().child(field))
                .child(browse);
            let label = self.label(t("Credentials file"), &["nats_creds"], cx);
            let h = hint(t("A .creds file: the user's JWT and NKey seed"), cx);
            rows.push(self.row("credentials-file", label, creds, h));
        }
    }

    /// MQTT's rows of this request only: who it is and its last will.
    fn mqtt_rows(
        &mut self,
        rows: &mut Vec<Stateful<Div>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = self.mqtt.clone();
        let hint = |text: &str, cx: &App| Self::hint(text, cx);
        let plain = |text: &str| div().text_sm().child(text.to_owned());
        let field = self.field("client_id", t("random"), "", false, false, window, cx);
        let h = hint(
            t("A broker drops the older of two connections with the same ID"),
            cx,
        );
        rows.push(self.row("client-id", plain(t("Client ID")), field, h));

        // QoS and Retain under the topic, not beside it, as egui lays them out.
        let topic = self.field(
            "will_topic",
            "devices/42/status",
            "",
            false,
            false,
            window,
            cx,
        );
        let qos_items = (0..=2u8)
            .map(|q| (format!("QoS {q}"), q == m.will_qos))
            .collect();
        let pick: Pick = Rc::new(|this, ix| this.mqtt.will_qos = ix as u8);
        let qos = self.picker(
            "will-qos",
            &format!("QoS {}", m.will_qos),
            qos_items,
            pick,
            cx,
        );
        let retain = self
            .check(
                "will-retain",
                m.will_retain,
                false,
                |this, on| this.mqtt.will_retain = on,
                cx,
            )
            .label(t("Retain"));
        let will = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(topic)
            .child(div().flex().items_center().gap_2().child(qos).child(retain));
        let h = hint(
            t("The broker publishes it if the connection drops without a goodbye"),
            cx,
        );
        rows.push(self.row("last-will", plain(t("Last will")), will, h));

        let no_will = m.will_topic.trim().is_empty();
        let field = self.field("will_payload", "offline", "", no_will, false, window, cx);
        rows.push(self.row(
            "will-message",
            plain(t("Will message")),
            field,
            div().into_any_element(),
        ));

        let content = self.field(
            "will_content_type",
            "text/plain",
            "",
            no_will,
            false,
            window,
            cx,
        );
        let expiry = self.field("will_expiry", "", "s", no_will, false, window, cx);
        let pair = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().child(content))
            .child(div().text_sm().child(t("Expires after")))
            .child(div().w(px(80.)).child(expiry));
        let h = match self.errors.get("will_expiry") {
            Some(error) => Self::warn(error.clone(), RED),
            None => hint(
                t("MQTT 5.0. Expiry 0: the broker keeps it until it's delivered"),
                cx,
            ),
        };
        rows.push(self.row("will-content-type", plain(t("Will content type")), pair, h));
    }

    /// NATS's row of this request only.
    fn nats_rows(
        &mut self,
        rows: &mut Vec<Stateful<Div>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plain = |text: &str| div().text_sm().child(text.to_owned());
        let creds_set = !self.effect().nats_creds.trim().is_empty();
        let field = self.field("nats_nkey", "SUAC…", "", creds_set, true, window, cx);
        let h = Self::hint(
            t("Signs the server's challenge; the credentials file wins"),
            cx,
        );
        rows.push(self.row("nkey-seed", plain(t("NKey seed")), field, h));
    }
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        // A folder's protocol rows last, under headings: most requests are HTTP.
        let folder = self.method == "*";
        if !folder {
            self.protocol_rows(&mut rows, window, cx);
        }
        match self.method.as_str() {
            "MQTT" => self.mqtt_rows(&mut rows, window, cx),
            "NATS" => self.nats_rows(&mut rows, window, cx),
            _ => {}
        }
        self.connection_rows(&mut rows, window, cx);
        if folder {
            self.protocol_rows(&mut rows, window, cx);
        }
        let muted = cx.theme().muted_foreground;
        let note = match self.method.as_str() {
            "NATS" => Some(t(
                "Username and password go in Auth (Basic), a token in Auth (Bearer). tls:// requires TLS, with the network settings' certificates; nats:// upgrades when the server asks. NATS connects directly: the proxy settings don't apply.",
            )),
            "MQTT" => Some(t(
                "Username and password go in Auth (Basic). ws:// and wss:// carry MQTT over WebSocket (path as the broker says, often /mqtt). mqtts:// and wss:// use the certificate settings in Network settings, and the connection goes through its proxy.",
            )),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(rows.into_iter().map(|row| row.test_support()))
            .when(self.method != "*", |col| {
                col.child(
                    div().pt_2().flex().child(
                        Button::new(self.id("reset"))
                            .outline()
                            .small()
                            .label(forms::reset_label(&self.inherited))
                            .disabled(self.unchanged)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Reset))),
                    ),
                )
            })
            .when_some(note, |col, note| {
                col.child(div().text_sm().text_color(muted).child(note))
            })
    }
}

impl crate::window::ApiWindow {
    pub(crate) fn settings_event(
        &mut self,
        form: &Entity<SettingsForm>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.wb.open else {
            return;
        };
        let d = &mut open.draft;
        match event {
            SettingsEvent::Changed => {
                let f = form.read(cx);
                d.settings = f.own.clone();
                match d.method.as_str() {
                    "MQTT" => d.mqtt = f.mqtt.clone(),
                    "NATS" => d.nats = f.nats.clone(),
                    _ => {}
                }
            }
            // The sync below would put the form back to before the choice.
            SettingsEvent::Picked(file) => {
                apitool_core::uploads::picked(&open.path, file);
                return self.wb.ws.picked(file);
            }
            SettingsEvent::Reset => d.reset_settings(),
        }
        self.sync_request(window, cx);
        cx.notify();
    }
}
