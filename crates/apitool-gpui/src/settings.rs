use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use apitool_core::appearance::{DEFAULT_SIZE, SIZES, Theme as Look};
use apitool_core::i18n::{Lang, t, tf};
use apitool_core::logfile::Level;
use apitool_core::net::{ProxyMode, USER_AGENT};
use apitool_core::sync::{EVERY, Provider, Resolution};
use apitool_core::update::{CURRENT, Check, Edition, RESTART};
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::forms;
use apitool_core::workbench::mcp::{MCP_CLIENTS, cli_path, mcp_hint, mcp_setup};
use apitool_core::workbench::tabs::{SettingsTab, Update};
use apitool_core::workbench::text::system_proxy_note;
use apitool_core::workbench::vars::clip;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, IndexPath, Selectable as _, Sizable as _,
    StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::named;
use crate::theme;
use crate::window::{ApiWindow, Bench, Confirm, DIALOG_MARGIN, Dismiss};

type Fonts = SelectState<Vec<SharedString>>;

/// A text field of Settings and where in the workbench it writes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Field {
    ProxyUrl,
    NoProxy,
    PacUrl,
    CaFile,
    ClientCert,
    CertPassword,
    Timeout,
    UserAgent,
    Accept,
    McpHost,
    McpPort,
    Repo,
    Branch,
    Token,
    Passphrase,
    /// A host's certificate row: host, certificate, password.
    HostCert(usize, usize),
}

impl Field {
    fn get(self, wb: &Bench) -> String {
        let net = wb.network_editor.as_ref().unwrap_or(&wb.network);
        match self {
            Field::ProxyUrl => net.proxy_url.clone(),
            Field::NoProxy => net.no_proxy.clone(),
            Field::PacUrl => net.pac_url.clone(),
            Field::CaFile => net.ca_file.clone(),
            Field::ClientCert => net.client_cert.clone(),
            Field::CertPassword => net.client_cert_password.clone(),
            Field::Timeout => net.timeout_secs.to_string(),
            Field::UserAgent => (net.user_agent.clone()).unwrap_or_else(|| USER_AGENT.to_owned()),
            Field::Accept => net.accept.clone(),
            Field::McpHost => wb.mcp_bind_host.clone(),
            Field::McpPort => match wb.mcp_bind_port {
                0 => String::new(),
                port => port.to_string(),
            },
            Field::Repo => wb.remote.repo.clone(),
            Field::Branch => wb.remote.branch.clone(),
            Field::Token => wb.remote_token.clone(),
            Field::Passphrase => wb.remote_passphrase.clone(),
            Field::HostCert(i, col) => (net.host_certs.get(i))
                .map(|c| [&c.host, &c.cert, &c.password][col].clone())
                .unwrap_or_default(),
        }
    }

    /// Network's fields edit a copy, applied by Apply only: a proxy URL half typed would
    /// be used.
    fn set(self, wb: &mut Bench, text: &str) {
        let net = wb.network_editor.get_or_insert_with(|| wb.network.clone());
        match self {
            Field::ProxyUrl => net.proxy_url = text.into(),
            Field::NoProxy => net.no_proxy = text.into(),
            Field::PacUrl => net.pac_url = text.into(),
            Field::CaFile => net.ca_file = text.into(),
            Field::ClientCert => net.client_cert = text.into(),
            Field::CertPassword => net.client_cert_password = text.into(),
            Field::Timeout => {
                if let Ok(secs @ 1..=3600) = text.trim().parse::<u64>() {
                    net.timeout_secs = secs;
                }
            }
            // Unset follows the version; typing pins a value of its own.
            Field::UserAgent => net.user_agent = Some(text.into()),
            Field::Accept => net.accept = text.into(),
            Field::HostCert(i, col) => {
                if let Some(c) = net.host_certs.get_mut(i) {
                    *[&mut c.host, &mut c.cert, &mut c.password][col] = text.into();
                }
            }
            Field::McpHost => wb.mcp_bind_host = text.into(),
            Field::McpPort => match text.trim() {
                "" => wb.mcp_bind_port = 0,
                s if s == t("auto") => wb.mcp_bind_port = 0,
                s => {
                    if let Ok(port) = s.parse() {
                        wb.mcp_bind_port = port;
                    }
                }
            },
            Field::Repo => wb.remote.repo = text.into(),
            Field::Branch => wb.remote.branch = text.into(),
            Field::Token => wb.remote_token = text.into(),
            Field::Passphrase => wb.remote_passphrase = text.into(),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Field::ProxyUrl => t("http://user:pass@proxy.corp:8080 or socks5h://host:1080"),
            Field::NoProxy => t("Bypass: localhost,127.0.0.1,.corp.local"),
            Field::PacUrl => t("http://wpad/proxy.pac  or  C:\\path\\proxy.pac"),
            Field::CaFile => t("Extra CA bundle (PEM file path)"),
            Field::ClientCert => t("Client certificate (.pem with key, or .pfx / .p12)"),
            Field::CertPassword | Field::HostCert(_, 2) => t("PFX password"),
            Field::HostCert(_, 0) => t("*.corp.com or host:8443"),
            Field::HostCert(..) => t("Certificate; empty sends none"),
            Field::Timeout => "60",
            Field::UserAgent => t("Empty sends none"),
            Field::Accept => "*/*",
            Field::McpHost => "127.0.0.1",
            Field::McpPort => t("auto"),
            Field::Repo => t("owner/repository"),
            Field::Branch => "main",
            Field::Token => t("Personal access token"),
            Field::Passphrase => t("Passphrase, the same on every machine"),
        }
    }

    /// What's wrong with `text` in a number field.
    fn error(self, text: &str) -> Option<String> {
        match (self, text.trim()) {
            (Field::Timeout, text) => forms::number_error(text, 1, 3600),
            (Field::McpPort, "") => None,
            (Field::McpPort, text) if text == t("auto") => None,
            (Field::McpPort, text) => forms::number_error(text, 0, 65535),
            _ => None,
        }
    }

    fn masked(self) -> bool {
        matches!(
            self,
            Field::CertPassword | Field::Token | Field::Passphrase | Field::HostCert(_, 2)
        )
    }
}

/// Settings' own fields, which keep copies of what the workbench holds.
pub(crate) struct SettingsFields {
    inputs: Vec<(Field, Entity<InputState>)>,
    /// What each input was last filled from: refilled only when the workbench changed.
    shown: HashMap<Field, String>,
    errors: HashMap<Field, String>,
    ui_font: Entity<Fonts>,
    code_font: Entity<Fonts>,
    size: Entity<SliderState>,
    fonts: Vec<SharedString>,
    /// Settings or the cookie jar was over the window at the last sync.
    open: bool,
    subscriptions: Vec<Subscription>,
}

impl SettingsFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let ui_font = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx).searchable(true));
        let code_font =
            cx.new(|cx| SelectState::new(Vec::new(), None, window, cx).searchable(true));
        let size = cx.new(|_| {
            SliderState::new()
                .min(*SIZES.start())
                .max(*SIZES.end())
                .step(0.5)
                .default_value(DEFAULT_SIZE)
        });
        let subscriptions = vec![
            cx.subscribe_in(&ui_font, window, |this, _, e, w, cx| {
                this.font_picked(false, e, w, cx)
            }),
            cx.subscribe_in(&code_font, window, |this, _, e, w, cx| {
                this.font_picked(true, e, w, cx)
            }),
            cx.subscribe_in(&size, window, |this, _, e: &SliderEvent, w, cx| {
                let SliderEvent::Change(v) = e else { return };
                this.wb.appearance.size = v.start();
                this.look(w, cx);
            }),
        ];
        let mut this = Self {
            inputs: Vec::new(),
            shown: HashMap::new(),
            errors: HashMap::new(),
            ui_font,
            code_font,
            size,
            fonts: Vec::new(),
            open: false,
            subscriptions,
        };
        use Field::*;
        for field in [
            ProxyUrl,
            NoProxy,
            PacUrl,
            CaFile,
            ClientCert,
            CertPassword,
            Timeout,
            UserAgent,
            Accept,
            McpHost,
            McpPort,
            Repo,
            Branch,
            Token,
            Passphrase,
        ] {
            this.add(field, window, cx);
        }
        this
    }

    fn add(&mut self, field: Field, window: &mut Window, cx: &mut Context<ApiWindow>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(field.hint())
                .masked(field.masked())
        });
        let sub = cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
            this.settings_input(field, input, event, window, cx)
        });
        self.subscriptions.push(sub);
        self.inputs.push((field, input));
    }

    #[cfg(test)]
    pub(crate) fn error(&self, field: Field) -> Option<String> {
        self.errors.get(&field).cloned()
    }

    pub(crate) fn input(&self, field: Field) -> Option<&Entity<InputState>> {
        (self.inputs.iter())
            .find(|(f, _)| *f == field)
            .map(|(_, input)| input)
    }
}

impl ApiWindow {
    fn settings_input(
        &mut self,
        field: Field,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                match field.error(&text) {
                    Some(error) => self.settings_ui.errors.insert(field, error),
                    None => self.settings_ui.errors.remove(&field),
                };
                field.set(&mut self.wb, &text);
                let now = field.get(&self.wb);
                self.settings_ui.shown.insert(field, now);
                cx.notify();
            }
            // Not per keystroke: half a port number would bind somewhere else first.
            InputEvent::Blur | InputEvent::PressEnter { .. }
                if matches!(field, Field::McpHost | Field::McpPort) =>
            {
                self.wb.mcp_rebind = true;
            }
            _ => {}
        }
    }

    fn font_picked(
        &mut self,
        code: bool,
        event: &SelectEvent<Vec<SharedString>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(Some(name)) = event else {
            return;
        };
        let name = match name.as_ref() == t("Default") {
            true => String::new(),
            false => name.to_string(),
        };
        match code {
            true => self.wb.appearance.code_font = name,
            false => self.wb.appearance.ui_font = name,
        }
        self.look(window, cx);
    }

    /// The language, theme, fonts and size as Settings has them, at once.
    pub(crate) fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        apitool_core::i18n::set(self.wb.appearance.language);
        theme::set(&self.wb.appearance, window, cx);
        cx.notify();
    }

    /// Fills Settings' fields from the workbench, and moves the focus into Settings or the
    /// cookie jar as one opens and back out as it closes.
    pub(crate) fn sync_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.wb.settings || self.wb.cookie_manager;
        if open && !self.settings_ui.open && self.wb.dialog.is_none() {
            window.focus(&self.modal, cx);
        } else if !open && self.modal.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        self.settings_ui.open = open;
        if !self.wb.settings {
            return;
        }
        if self.wb.network_editor.is_none() {
            self.wb.network_editor = Some(self.wb.network.clone());
        }
        let rows = (self.wb.network_editor.as_ref()).map_or(0, |n| n.host_certs.len());
        for i in 0..rows {
            if self.settings_ui.input(Field::HostCert(i, 0)).is_none() {
                for col in 0..3 {
                    self.settings_ui.add(Field::HostCert(i, col), window, cx);
                }
            }
        }
        let inputs = self.settings_ui.inputs.clone();
        for (field, input) in inputs {
            let now = field.get(&self.wb);
            if self.settings_ui.shown.get(&field) != Some(&now) {
                input.update(cx, |i, cx| i.set_value(now.clone(), window, cx));
                self.settings_ui.errors.remove(&field);
                self.settings_ui.shown.insert(field, now);
            }
        }
        let kept = [
            (Field::Token, self.wb.remote_token_saved),
            (Field::Passphrase, self.wb.remote_passphrase_saved),
        ];
        for (field, saved) in kept {
            let hint = match (field, saved) {
                (Field::Token, true) => t("Token kept; type to replace"),
                (Field::Passphrase, true) => t("Passphrase kept; type to replace"),
                _ => field.hint(),
            };
            if let Some(input) = self.settings_ui.input(field) {
                input.update(cx, |i, cx| i.set_placeholder(hint, window, cx));
            }
        }
        if self.settings_ui.fonts.is_empty() {
            let mut fonts = cx.text_system().all_font_names();
            fonts.sort_by_key(|f| f.to_lowercase());
            fonts.dedup();
            let default = SharedString::from(t("Default"));
            self.settings_ui.fonts = std::iter::once(default)
                .chain(fonts.into_iter().map(SharedString::from))
                .collect();
        }
        let a = self.wb.appearance.clone();
        for (state, picked) in [
            (self.settings_ui.ui_font.clone(), &a.ui_font),
            (self.settings_ui.code_font.clone(), &a.code_font),
        ] {
            let fonts = self.settings_ui.fonts.clone();
            let at = match picked.is_empty() {
                true => Some(0),
                false => fonts.iter().position(|f| f.as_ref() == picked.as_str()),
            };
            state.update(cx, |s, cx| {
                if s.selected_index(cx).map(|i| i.row) != at {
                    s.set_items(fonts, window, cx);
                    s.set_selected_index(at.map(IndexPath::new), window, cx);
                }
            });
        }
        self.settings_ui.size.update(cx, |s, cx| {
            if s.value().start() != a.size {
                s.set_value(a.size, window, cx);
            }
        });
    }

    pub(crate) fn open_settings(
        &mut self,
        tab: Option<SettingsTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.wb.settings = true;
        if let Some(tab) = tab {
            self.wb.settings_tab = tab;
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.close_settings();
        self.sync(window, cx);
        cx.notify();
    }

    fn apply_network(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.apply_network_editor(&self.repaint.clone());
        self.sync(window, cx);
        cx.notify();
    }

    /// Restart now: the window closes as on quitting, and the new apitool starts once it
    /// has (`restart_on_quit`).
    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        RESTART.store(true, Ordering::Relaxed);
        if self.closing(window, cx) {
            cx.quit();
        }
    }

    /// A menu of `options` under a button showing the one `current` is; `pick` sets it.
    fn choice<T: Copy + PartialEq + 'static>(
        button: Button,
        current: T,
        options: Vec<(T, SharedString)>,
        pick: impl Fn(&mut ApiWindow, T) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = (options.iter())
            .find(|(v, _)| *v == current)
            .map(|(_, label)| label.clone())
            .unwrap_or_default();
        let this = cx.entity().downgrade();
        let pick = Rc::new(pick);
        button
            .outline()
            .small()
            .dropdown_caret(true)
            .label(shown)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in options.clone() {
                    let (this, pick) = (this.clone(), pick.clone());
                    let item = PopupMenuItem::new(label)
                        .checked(value == current)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                pick(this, value);
                                this.sync(window, cx);
                                cx.notify();
                            });
                        });
                    menu = menu.item(item);
                }
                menu
            })
            .into_any_element()
    }

    fn check(
        id: impl Into<ElementId>,
        label: &str,
        on: bool,
        set: impl Fn(&mut ApiWindow, bool) + 'static,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(id)
            .label(label.to_owned())
            .checked(on)
            .on_click(cx.listener(move |this, on: &bool, window, cx| {
                set(this, *on);
                this.sync(window, cx);
                cx.notify();
            }))
    }

    /// What a number field takes, or what's wrong with what was typed in it.
    fn number_note(&self, field: Field, min: u64, max: u64, unit: &str, cx: &App) -> Div {
        let (text, color) = match self.settings_ui.errors.get(&field) {
            Some(error) => (error.clone(), cx.theme().danger),
            None => (
                forms::number_range(min, max, unit),
                cx.theme().muted_foreground,
            ),
        };
        div().text_xs().text_color(color).child(text)
    }

    fn field(&self, field: Field) -> AnyElement {
        match self.settings_ui.input(field) {
            Some(input) => Input::new(input).small().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn general_tab(&self, cx: &mut Context<Self>) -> Div {
        let a = &self.wb.appearance;
        let toggle = |id: (&'static str, usize), label: &str, on: bool| {
            Button::new(id)
                .small()
                .label(label.to_owned())
                .selected(on)
                .toggled(on)
        };
        let language = div().flex().gap_1().children(
            [(Lang::English, "English"), (Lang::ZhTw, "繁體中文")]
                .into_iter()
                .enumerate()
                .map(|(i, (lang, name))| {
                    toggle(("language", i), name, a.language == lang).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.wb.appearance.language = lang;
                            this.look(window, cx);
                        },
                    ))
                }),
        );
        let themes = [
            (Look::System, t("System")),
            (Look::Light, t("Light")),
            (Look::Dark, t("Dark")),
        ];
        let theme = div()
            .flex()
            .gap_1()
            .children(themes.into_iter().enumerate().map(|(i, (look, name))| {
                toggle(("theme", i), name, a.theme == look).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.wb.appearance.theme = look;
                        this.look(window, cx);
                    },
                ))
            }));
        let size = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(200.)).child(Slider::new(&self.settings_ui.size)))
            .child(div().text_sm().child(format!("{} pt", a.size)))
            .when(a.size != DEFAULT_SIZE, |row| {
                row.child(
                    Button::new("size-reset")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Undo2)
                        .tooltip(t("Reset"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.appearance.size = DEFAULT_SIZE;
                            this.look(window, cx);
                            this.sync(window, cx);
                        })),
                )
            });
        let level_name = |l| match l {
            Level::Error => t("Errors"),
            Level::Warn => t("Warnings"),
            Level::Info => t("Info"),
            Level::Debug => t("Debug"),
            Level::Trace => t("Trace"),
        };
        let levels = Level::ALL.map(|l| (l, level_name(l).into())).to_vec();
        let log = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Self::choice(
                    Button::new("log-level").tooltip(t(
                        "How much goes into apitool.log. Debug adds each step of a request or stream: proxy picked, connection, TLS, redirects, status. Trace also each message's size. Headers, bodies and tokens are never written, nor a URL's query.",
                    )),
                    self.wb.log_level,
                    levels,
                    |this, level| {
                        this.wb.log_level = level;
                        apitool_core::logfile::set_level(level);
                    },
                    cx,
                ),
            )
            .when_some(apitool_core::logfile::path(), |row, path| {
                row.child(
                    Button::new("open-logs")
                        .ghost()
                        .xsmall()
                        .icon(IconName::FolderOpen)
                        .tooltip(path.display().to_string())
                        .on_click(cx.listener(move |this, _, _, _| {
                            if let Some(dir) = path.parent()
                                && let Err(e) =
                                    apitool_core::auth::open_browser(&dir.display().to_string())
                            {
                                this.wb.fail(e);
                            }
                        })),
                )
            });
        let history = Self::check(
            "keep-responses",
            t("Keep each request's last 10 responses"),
            !self.wb.forget_responses,
            |this, keep| this.wb.forget_responses = !keep,
            cx,
        )
        .tooltip(t(
            "Each Send keeps its response for the response's History menu (the clock icon). Examples are separate: only Save as example adds one.",
        ));
        // Windows: a window keeps the title bar it was made with.
        let later = cfg!(windows) && self.chrome.frameless == Some(a.system_title_bar);
        let title_bar = self.chrome.frameless.is_some().then(|| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    Checkbox::new("system-title-bar")
                        .label(t("Show the system's title bar"))
                        .checked(a.system_title_bar)
                        .on_click(cx.listener(|this, on: &bool, window, cx| {
                            this.set_system_title_bar(*on, window);
                            this.sync(window, cx);
                            cx.notify();
                        })),
                )
                .when(later, |row| {
                    row.child(
                        Button::new("title-bar-restart")
                            .small()
                            .label(t("Restart now"))
                            .tooltip(t("The title bar changes when apitool starts again"))
                            .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
                    )
                })
        });
        let mut now = self.wb.copied.clone();
        let copied = (now.switches().into_iter().enumerate()).map(|(i, (name, on))| {
            Self::check(
                ("copied", i),
                name,
                *on,
                move |this, on| *this.wb.copied.switches()[i].1 = on,
                cx,
            )
            .min_w(px(104.))
        });
        let copied = div()
            .flex_1()
            .flex()
            .flex_wrap()
            .gap_x_1()
            .gap_y_2()
            .children(copied);
        let copied_label = div()
            .id("copied-label")
            .w(px(130.))
            .flex_none()
            .text_sm()
            // As the checkboxes beside it.
            .line_height(relative(1.))
            .child(t("Duplicate copies"))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(t(
                    "For requests, and for folders with the requests in them. The name, method, URL and params always go along, as do a gRPC method and MQTT and NATS topics.",
                ))
                .build(window, cx)
            });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(row(t("Language"), language))
            .child(row(t("Theme"), theme))
            .child(row(
                t("Interface font"),
                div()
                    .w(px(260.))
                    .child(Select::new(&self.settings_ui.ui_font).small()),
            ))
            .child(row(
                t("Code font"),
                div()
                    .w(px(260.))
                    .child(Select::new(&self.settings_ui.code_font).small()),
            ))
            .child(row(t("Text size"), size))
            .children(title_bar.map(|choice| row(t("Title bar"), choice)))
            .child(row(t("Log"), log))
            .child(row(t("Response history"), history))
            .child(div().flex().gap_3().child(copied_label).child(copied))
    }

    fn network_tab(&self, cx: &mut Context<Self>) -> Div {
        let Some(net) = &self.wb.network_editor else {
            return div();
        };
        let muted = cx.theme().muted_foreground;
        let note = |text: &str| div().text_xs().text_color(muted).child(text.to_owned());
        let modes = [
            (ProxyMode::System, t("System")),
            (ProxyMode::None, t("None")),
            (ProxyMode::Manual, t("Manual")),
            (ProxyMode::Pac, t("PAC script")),
        ];
        let at = modes.iter().position(|(m, _)| *m == net.proxy);
        let proxy = RadioGroup::horizontal("proxy-mode")
            .selected_index(at)
            .children(
                modes
                    .iter()
                    .map(|(_, label)| Radio::new(*label).label(*label)),
            )
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if let (Some(net), Some((mode, _))) = (&mut this.wb.network_editor, modes.get(*ix))
                {
                    net.proxy = *mode;
                }
                this.sync(window, cx);
                cx.notify();
            }));
        let skipped = (self.wb.client.get()).and_then(|c| c.as_ref().ok()?.note.clone());
        let browse = |id: (&'static str, usize), field: Field, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .small()
                .icon(IconName::FolderOpen)
                .tooltip(t("Choose a file"))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.browse_into(field, window, cx)),
                )
        };
        let file_row = |field: Field, id: (&'static str, usize), cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().child(self.field(field)))
                .child(browse(id, field, cx))
        };
        let proxy_more = match net.proxy {
            ProxyMode::System => {
                let (text, warn) = system_proxy_note(skipped.as_deref());
                let color = match warn {
                    true => theme::color(apitool_core::workbench::palette::ORANGE),
                    false => muted,
                };
                div().child(named("proxy-note", text).text_xs().text_color(color))
            }
            ProxyMode::None => div().child(
                named("proxy-note", t("Connect directly, ignoring OS settings."))
                    .text_xs()
                    .text_color(muted),
            ),
            ProxyMode::Manual => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.field(Field::ProxyUrl))
                .child(self.field(Field::NoProxy)),
            ProxyMode::Pac => file_row(Field::PacUrl, ("pac-browse", 0), cx),
        };
        let pfx = |path: &str| {
            let path = path.to_lowercase();
            path.ends_with(".pfx") || path.ends_with(".p12")
        };
        let hosts = (0..net.host_certs.len()).map(|i| {
            let cert = &net.host_certs[i];
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().w(px(150.)).child(self.field(Field::HostCert(i, 0))))
                .child(div().flex_1().child(self.field(Field::HostCert(i, 1))))
                .child(browse(("host-cert-browse", i), Field::HostCert(i, 1), cx))
                .when(pfx(&cert.cert), |row| {
                    row.child(div().w(px(100.)).child(self.field(Field::HostCert(i, 2))))
                })
                .child(
                    Button::new(("host-cert-remove", i))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip(t("Remove"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(net) = &mut this.wb.network_editor
                                && i < net.host_certs.len()
                            {
                                net.host_certs.remove(i);
                            }
                            this.sync(window, cx);
                            cx.notify();
                        })),
                )
        });
        let hosts: Vec<Div> = hosts.collect();
        let agent_reset = net.user_agent.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note(t(
                "Stored on this machine only (in apitool.db), never exported.",
            )))
            .child(heading(t("Proxy")))
            .child(proxy)
            .child(proxy_more)
            .child(heading(t("Certificates")))
            .child(note(t(
                "The OS certificate store is always trusted; these are added on top.",
            )))
            .child(file_row(Field::CaFile, ("ca-browse", 0), cx))
            .child(file_row(Field::ClientCert, ("cert-browse", 0), cx))
            .when(pfx(&net.client_cert), |col| {
                col.child(self.field(Field::CertPassword))
            })
            .children(hosts)
            .child(
                div().child(
                    Button::new("host-cert-add")
                        .ghost()
                        .small()
                        .icon(IconName::Plus)
                        .label(t("Certificate for a host"))
                        .tooltip(t("Checked in order before the one above"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(net) = &mut this.wb.network_editor {
                                net.host_certs.push(Default::default());
                            }
                            this.sync(window, cx);
                            cx.notify();
                        })),
                ),
            )
            .child(Self::check(
                "insecure",
                t("Skip TLS certificate verification"),
                net.insecure,
                |this, on| {
                    if let Some(net) = &mut this.wb.network_editor {
                        net.insecure = on;
                    }
                },
                cx,
            ))
            .when(net.insecure, |col| {
                col.child(div().text_xs().text_color(cx.theme().danger).child(t(
                    "Requests accept any server certificate; updates and sync still check it. Use only to diagnose CA problems.",
                )))
            })
            .child(heading(t("Timeout")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(80.)).child(self.field(Field::Timeout)))
                    .child(div().text_sm().child("s"))
                    .child(note(t(
                        "For each request, unless its Settings tab sets its own",
                    ))),
            )
            .child(self.number_note(Field::Timeout, 1, 3600, "s", cx))
            .child(heading(t("Default headers")))
            .child(note(t("Sent with every request that doesn't set its own.")))
            .child(row(
                "User-Agent",
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().child(self.field(Field::UserAgent)))
                    .when(agent_reset, |row| {
                        row.child(
                            Button::new("agent-reset")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Undo2)
                                .tooltip(tf("Reset to {}", &[&USER_AGENT]))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(net) = &mut this.wb.network_editor {
                                        net.user_agent = None;
                                    }
                                    this.sync(window, cx);
                                    cx.notify();
                                })),
                        )
                    }),
            ))
            .child(row(
                "Accept",
                div().flex_1().child(self.field(Field::Accept)),
            ))
            .child(row(
                "Accept-Encoding",
                Self::check(
                    "gzip",
                    "gzip",
                    net.gzip,
                    |this, on| {
                        if let Some(net) = &mut this.wb.network_editor {
                            net.gzip = on;
                        }
                    },
                    cx,
                )
                .tooltip(t(
                    "Off: no Accept-Encoding, and a compressed body is shown as it came.",
                )),
            ))
    }

    /// A file for a Network field, from the system's file dialog.
    fn browse_into(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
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
                    this.wb.picked_setting(&path);
                    field.set(&mut this.wb, &path);
                    this.sync(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn updates_tab(&self, cx: &mut Context<Self>) -> Div {
        let label = |c| match c {
            Check::Never => t("Don't check"),
            Check::AtStart => t("Check when apitool starts"),
            Check::Daily => t("Check every day"),
            Check::Weekly => t("Check every week"),
        };
        let checks = [Check::Never, Check::AtStart, Check::Daily, Check::Weekly]
            .map(|c| (c, label(c).into()))
            .to_vec();
        let busy = matches!(self.wb.update, Update::Checking | Update::Installing(_));
        let muted = cx.theme().muted_foreground;
        let news: Div = match &self.wb.update {
            Update::Idle => div().text_color(muted).child(format!("apitool {CURRENT}")),
            Update::Checking => div().text_color(muted).child("…"),
            Update::UpToDate => div().child(tf("apitool {} is the latest", &[&CURRENT])),
            Update::Available(r) => {
                let release = r.clone();
                let page = r.page.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(tf("{} is available", &[&r.version]))
                    .when(r.archive.is_some(), |row| {
                        row.child(
                            Button::new("install-update")
                                .small()
                                .label(t("Install"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.wb
                                        .install_update(release.clone(), &this.repaint.clone());
                                    this.sync(window, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("release-notes")
                            .link()
                            .label(t("Release notes"))
                            .on_click(move |_, _, cx| {
                                if apitool_core::auth::link_opens(&page) {
                                    cx.open_url(&page);
                                }
                            }),
                    )
            }
            Update::Installing(v) => div().child(tf("Installing {}…", &[v])),
            Update::Installed(v) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(tf("{} is installed and starts next time", &[v]))
                .child(
                    Button::new("restart-now")
                        .small()
                        .label(t("Restart now"))
                        .on_click(cx.listener(|this, _, window, cx| this.restart(window, cx))),
                ),
            Update::Failed(e) => div()
                .text_color(theme::color(apitool_core::workbench::palette::ORANGE))
                .child(clip(e, 200)),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(named("update-check-label", t("Check for updates")).text_sm())
                    .child(Self::choice(
                        Button::new("update-check"),
                        self.wb.updates.check,
                        checks,
                        |this, c| this.wb.updates.check = c,
                        cx,
                    ))
                    .child(
                        Self::check(
                            "auto-install",
                            t("Install automatically"),
                            self.wb.updates.install,
                            |this, on| this.wb.updates.install = on,
                            cx,
                        )
                        .tooltip(t("Downloads it in the background; it starts next time")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        Button::new("check-now")
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(t("Check now"))
                            .tooltip(t("Check for an update now"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.check_updates(&this.repaint.clone());
                                this.sync(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(news),
            )
    }

    fn mcp_tab(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let orange = theme::color(apitool_core::workbench::palette::ORANGE);
        let clients = (MCP_CLIENTS.iter().enumerate())
            .map(|(i, name)| (i, SharedString::from(*name)))
            .collect();
        let window_on = self.wb.mcp_window;
        let cli = cli_path();
        let mut col = div()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(named("mcp-client-label", t("Client")))
                    .child(Self::choice(
                        Button::new("mcp-client"),
                        self.wb.mcp_client,
                        clients,
                        |this, i| this.wb.mcp_client = i,
                        cx,
                    ))
                    .child(
                        Self::check(
                            "mcp-window",
                            t("Let it operate this window"),
                            window_on,
                            |this, on| this.wb.mcp_window = on,
                            cx,
                        )
                        .tooltip(t(
                            "While apitool runs, the client can also see what's open, open requests, press Send and switch environments here. Without it, the client works on the workspace, even with apitool closed.",
                        )),
                    ),
            )
            .when(window_on, |col| {
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(t("Host"))
                        .child(div().w(px(120.)).child(self.field(Field::McpHost)))
                        .child(t("Port"))
                        .child(div().w(px(80.)).child(self.field(Field::McpPort))),
                )
                .child(self.number_note(Field::McpPort, 0, 65535, "", cx))
                .child(div().text_xs().text_color(muted).child(t(
                    "127.0.0.1: this machine only. 0.0.0.0: other machines too; every call still needs the token.",
                )))
            });
        if let Ok(cli) = &cli
            && !cli.exists()
        {
            let at = cli.display();
            col = col.child(
                div()
                    .text_color(orange)
                    .child(tf("apitool-cli isn't at {}", &[&at])),
            );
        }
        match &self.wb.mcp {
            Some(Err(e)) => {
                col = col.child(
                    div()
                        .text_color(orange)
                        .child(tf("Can't serve MCP: {}", &[e])),
                );
            }
            Some(Ok(host)) if window_on => {
                let url = format!(
                    "http://{}/mcp",
                    apitool_core::workbench::mcp::reach(host.addr)
                );
                let token = host.token.clone();
                col = col
                    .child(
                        div()
                            .text_color(muted)
                            .child(tf("Serving this window on {}", &[&url])),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(t("Token"))
                            .child(div().font_family(cx.theme().mono_font_family.clone()).child(token.clone()))
                            .child(
                                Button::new("copy-token")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Copy)
                                    .tooltip(t(
                                        "Sent as Authorization: Bearer by a client that connects over HTTP. New each start.",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(token.clone()));
                                        this.wb.status = t("Copied the token").into();
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            _ => {}
        }
        if let Ok(cli) = &cli {
            let client = self.wb.mcp_client;
            let setup = mcp_setup(client, cli, &self.wb.ws.root, window_on);
            let copied = setup.clone();
            col = col
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(setup),
                        )
                        .child(
                            Button::new("copy-setup")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(t("Copy"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copied.clone(),
                                    ));
                                    let name = MCP_CLIENTS[client];
                                    this.wb.status = tf("Copied the setup for {}", &[&name]);
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().text_xs().text_color(muted).child(mcp_hint(client)));
        }
        col
    }

    fn sync_tab(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let remote = &self.wb.remote;
        let providers = [Provider::GitHub, Provider::GitLab]
            .map(|p| (p, p.name().into()))
            .to_vec();
        let every = |m: u32| match m {
            0 => t("Off").to_owned(),
            60 => t("Every hour").to_owned(),
            m => tf("Every {} minutes", &[&m]),
        };
        let everies = EVERY.map(|m| (m, every(m).into())).to_vec();
        let scope = match remote.provider {
            Provider::GitHub => {
                t("A fine-grained token with Contents: read and write on the repository")
            }
            Provider::GitLab => t("A token with the api scope"),
        };
        let page = remote.token_page();
        let share = remote.share;
        type Tick = fn(&mut ApiWindow, bool);
        let shares: [(&str, &str, bool, Tick); 4] = [
            (
                "share-secrets",
                t("Secret values"),
                share.secrets,
                |w, on| w.wb.remote.share.secrets = on,
            ),
            ("share-history", t("History"), share.history, |w, on| {
                w.wb.remote.share.history = on
            }),
            ("share-cookies", t("Cookies"), share.cookies, |w, on| {
                w.wb.remote.share.cookies = on
            }),
            ("share-tokens", t("OAuth tokens"), share.tokens, |w, on| {
                w.wb.remote.share.tokens = on
            }),
        ];
        let why = self.wb.sync_blocked();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(row(
                t("Service"),
                Self::choice(
                    Button::new("remote-provider"),
                    remote.provider,
                    providers,
                    |this, p| this.wb.remote.provider = p,
                    cx,
                ),
            ))
            .child(row(
                t("Repository"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(230.)).child(self.field(Field::Repo)))
                    .child(div().text_sm().child(t("Branch")))
                    .child(div().w(px(90.)).child(self.field(Field::Branch))),
            ))
            .child(row(
                t("Token"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(230.)).id("sync-token").tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(scope).build(w, cx)
                    }).child(self.field(Field::Token)))
                    .child(
                        Button::new("create-token")
                            .link()
                            .label(t("Create a token"))
                            .tooltip(tf(
                                "Sign in to {} and make one with what sync needs filled in",
                                &[&remote.provider.name()],
                            ))
                            .on_click(move |_, _, cx| cx.open_url(&page)),
                    ),
            ))
            .child(row(
                t("Sync automatically"),
                Self::choice(
                    Button::new("remote-every").tooltip(t("When apitool starts, then this often")),
                    remote.every,
                    everies,
                    |this, m| this.wb.remote.every = m,
                    cx,
                ),
            ))
            .child(row(
                t("Also sync"),
                div().flex().gap_3().children(
                    shares.map(|(id, label, on, set)| Self::check(id, label, on, set, cx)),
                ),
            ))
            .when(share.any(), |col| {
                col.child(row(
                    t("Passphrase"),
                    div()
                        .w(px(230.))
                        .id("sync-passphrase")
                        .tooltip(|w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(t("What's ticked is encrypted with it before it leaves; another machine opens it with the same one.")).build(w, cx)
                        })
                        .child(self.field(Field::Passphrase)),
                ))
            })
            .child(row(
                "",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("sync-now")
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(t("Sync now"))
                            .disabled(why.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.sync_now(&this.repaint.clone());
                                this.sync(window, cx);
                                cx.notify();
                            })),
                    )
                    .when_some(why, |row, why| {
                        row.child(div().text_sm().text_color(muted).child(why))
                    }),
            ))
            .child(div().text_xs().text_color(muted).child(t(
                "To a private repository. What isn't ticked stays on this machine.",
            )))
    }

    /// Settings, over the window while `wb.settings`.
    pub(crate) fn settings_modal(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.wb.settings {
            return None;
        }
        let tab = self.wb.settings_tab;
        let tabs = [
            (SettingsTab::General, t("General")),
            (SettingsTab::Network, t("Network")),
            (SettingsTab::Updates, t("Updates")),
            (SettingsTab::Mcp, "MCP"),
            (SettingsTab::Sync, t("Sync")),
        ];
        let tab_row = div().flex().gap_1().children(tabs.into_iter().enumerate().map(
            |(i, (kind, label))| {
                Button::new(("settings-tab", i))
                    .small()
                    .label(label)
                    .selected(kind == tab)
                    .toggled(kind == tab)
                    .when(kind == SettingsTab::Mcp, |b| {
                        b.tooltip(t(
                            "Model Context Protocol: lets an LLM client such as Claude or Cursor use apitool",
                        ))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.wb.settings_tab = kind;
                        this.sync(window, cx);
                        cx.notify();
                    }))
            },
        ));
        let body = match tab {
            SettingsTab::General => self.general_tab(cx),
            SettingsTab::Network => self.network_tab(cx),
            SettingsTab::Updates => self.updates_tab(cx),
            SettingsTab::Mcp => self.mcp_tab(cx),
            SettingsTab::Sync => self.sync_tab(cx),
        };
        let changed = (self.wb.network_editor.as_ref()).is_some_and(|n| *n != self.wb.network);
        let apply = Button::new("settings-apply")
            .label(t("Apply"))
            .tooltip(t("Close drops what isn't applied"))
            .disabled(!changed)
            .when(changed, |b| b.primary())
            .on_click(cx.listener(|this, _, window, cx| this.apply_network(window, cx)));
        let footer = div()
            .flex()
            .gap_2()
            .when(tab == SettingsTab::Network, |row| row.child(apply))
            .child(
                Button::new("settings-close")
                    .label(t("Close"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("sponsor")
                    .link()
                    .label(t("Sponsor"))
                    .tooltip(t("Voluntary; it doesn't unlock anything"))
                    .on_click(|_, _, cx| cx.open_url(t("https://linzeyan.github.io/support/"))),
            );
        let card = Self::card(cx)
            .w(px(620.))
            .child(div().text_lg().font_semibold().child(t("Settings")))
            .child(tab_row)
            .child(
                div()
                    .id("settings-body")
                    .test_support()
                    .h(px(460.))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_3()
                    .child(body),
            )
            .child(footer);
        Some(self.modal_overlay(
            "settings",
            card,
            |this, window, cx| this.close_settings(window, cx),
            |this, window, cx| {
                if this.wb.settings_tab == SettingsTab::Network {
                    this.apply_network(window, cx);
                }
            },
            cx,
        ))
    }

    /// A modal over the window that isn't one of the workbench's dialogs (Settings, the
    /// cookie jar): Escape and Enter do what `dismiss` and `confirm` say.
    pub(crate) fn modal_overlay(
        &self,
        id: &'static str,
        card: Div,
        dismiss: fn(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>),
        confirm: fn(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .key_context("Question")
            .track_focus(&self.modal)
            .on_action(cx.listener(move |this, _: &Dismiss, w, cx| dismiss(this, w, cx)))
            .on_action(cx.listener(move |this, _: &Confirm, w, cx| confirm(this, w, cx)))
            .occlude()
            .absolute()
            .inset_0()
            .p(px(DIALOG_MARGIN))
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui_kit::hsla(0., 0., 0., 0.3))
            .child(card)
    }

    /// A sync found files changed on both sides: which stay.
    pub(crate) fn conflict_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::RemoteConflict(paths)) = &self.wb.dialog else {
            return None;
        };
        const SHOWN: usize = 8;
        let mono = cx.theme().mono_font_family.clone();
        let names = paths.iter().take(SHOWN).map(|path| {
            let name = path.strip_prefix("collections/").unwrap_or(path);
            let name = name.strip_suffix(".toml").unwrap_or(name).to_owned();
            div().text_sm().font_family(mono.clone()).child(name)
        });
        let more = (paths.len() > SHOWN).then(|| {
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tf("… and {} more", &[&(paths.len() - SHOWN)]))
        });
        let resolve = |id: &'static str, label: &str, resolution: Resolution| {
            Button::new(id)
                .label(label.to_owned())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.wb.dialog = None;
                    this.wb.start_sync(&this.repaint.clone(), Some(resolution));
                    this.sync(window, cx);
                    cx.notify();
                }))
        };
        let card = Self::card(cx)
            .w(px(440.))
            .child(div().font_semibold().child(t("Changed in both places")))
            .child(div().text_sm().child(tf(
                "Since the last sync, these changed both in {} and here. Which should \
                 stay? The other side's changes to them are lost.",
                &[&self.wb.remote.path()],
            )))
            .children(names)
            .children(more)
            .child(Self::buttons(
                Button::new("conflict-cancel")
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.dialog = None;
                        this.sync(window, cx);
                        cx.notify();
                    })),
                [
                    resolve(
                        "conflict-remote",
                        t("Use the repository's"),
                        Resolution::UseRemote,
                    ),
                    resolve(
                        "conflict-local",
                        t("Keep this machine's"),
                        Resolution::KeepLocal,
                    ),
                ],
            ));
        Some(card)
    }
}

fn row(label: &str, content: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(130.))
                .flex_none()
                .text_sm()
                .child(label.to_owned()),
        )
        .child(div().flex_1().flex().child(content))
}

fn heading(text: &str) -> Div {
    div()
        .pt_2()
        .text_sm()
        .font_semibold()
        .child(text.to_owned())
}

/// Starts the new apitool as this one quits, after Restart now: by then the window has
/// kept what it keeps.
pub fn restart_on_quit(cx: &mut App) {
    cx.on_app_quit(|_| async {
        if RESTART.load(Ordering::Relaxed)
            && let Err(e) = apitool_core::update::restart(Edition::Gpui)
        {
            eprintln!("apitool: restarting: {e}");
        }
    })
    .detach();
}
