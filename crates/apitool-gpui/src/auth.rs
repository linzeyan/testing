use std::collections::HashMap;
use std::rc::Rc;

use apitool_core::i18n::t;
use apitool_core::model::{Auth, Grant, Source};
use apitool_core::workbench::forms;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub enum AuthEvent {
    Changed,
    /// The page that sets the inherited auth was asked for.
    Follow,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Secret,
    /// Several lines, highlighted as the language named.
    Code(&'static str),
}

enum Field {
    Line(Entity<InputState>),
    Code(Entity<EditorState>),
}

impl Field {
    fn value(&self, cx: &App) -> String {
        match self {
            Field::Line(f) => f.read(cx).value().to_string(),
            Field::Code(f) => f.read(cx).value().to_string(),
        }
    }

    fn set(&self, text: &str, window: &mut Window, cx: &mut App) {
        if self.value(cx) == text {
            return;
        }
        let text = text.to_owned();
        match self {
            Field::Line(f) => f.update(cx, |f, cx| f.set_value(text, window, cx)),
            Field::Code(f) => f.update(cx, |f, cx| f.set_value(text, window, cx)),
        }
    }

    #[cfg(test)]
    fn id(&self) -> EntityId {
        match self {
            Field::Line(f) => f.entity_id(),
            Field::Code(f) => f.entity_id(),
        }
    }
}

/// The text a field edits in `auth`, if `auth` has it.
fn slot<'a>(auth: &'a mut Auth, key: &str) -> Option<&'a mut String> {
    Some(match (auth, key) {
        (Auth::Bearer { token }, "token") => token,
        (Auth::Basic { username, .. } | Auth::Digest { username, .. }, "username") => username,
        (Auth::Basic { password, .. } | Auth::Digest { password, .. }, "password") => password,
        (Auth::ApiKey { key, .. }, "key") => key,
        (Auth::ApiKey { value, .. }, "value") => value,
        (Auth::AwsV4(a), "aws-access") => &mut a.access_key,
        (Auth::AwsV4(a), "aws-secret") => &mut a.secret_key,
        (Auth::AwsV4(a), "aws-region") => &mut a.region,
        (Auth::AwsV4(a), "aws-service") => &mut a.service,
        (Auth::AwsV4(a), "aws-session") => &mut a.session_token,
        (Auth::OAuth1(o), "o1-consumer-key") => &mut o.consumer_key,
        (Auth::OAuth1(o), "o1-secret" | "o1-private-key") => &mut o.consumer_secret,
        (Auth::OAuth1(o), "o1-token") => &mut o.token,
        (Auth::OAuth1(o), "o1-token-secret") => &mut o.token_secret,
        (Auth::OAuth1(o), "o1-realm") => &mut o.realm,
        (Auth::Jwt(j), "jwt-secret" | "jwt-key") => &mut j.secret,
        (Auth::Jwt(j), "jwt-header") => &mut j.header,
        (Auth::Jwt(j), "jwt-payload") => &mut j.payload,
        (Auth::Jwt(j), "jwt-prefix") => &mut j.prefix,
        (Auth::Jwt(j), "jwt-param") => &mut j.query_key,
        (Auth::Hawk(h), "hawk-id") => &mut h.id,
        (Auth::Hawk(h), "hawk-key") => &mut h.key,
        (Auth::Hawk(h), "hawk-user") => &mut h.user,
        (Auth::Hawk(h), "hawk-nonce") => &mut h.nonce,
        (Auth::Hawk(h), "hawk-ext") => &mut h.ext,
        (Auth::Hawk(h), "hawk-app") => &mut h.app,
        (Auth::Hawk(h), "hawk-dlg") => &mut h.dlg,
        (Auth::Hawk(h), "hawk-ts") => &mut h.timestamp,
        (Auth::EdgeGrid(e), "eg-access") => &mut e.access_token,
        (Auth::EdgeGrid(e), "eg-client") => &mut e.client_token,
        (Auth::EdgeGrid(e), "eg-secret") => &mut e.client_secret,
        (Auth::EdgeGrid(e), "eg-base") => &mut e.base_url,
        (Auth::EdgeGrid(e), "eg-headers") => &mut e.headers_to_sign,
        (Auth::EdgeGrid(e), "eg-max") => &mut e.max_body,
        (Auth::EdgeGrid(e), "eg-nonce") => &mut e.nonce,
        (Auth::EdgeGrid(e), "eg-ts") => &mut e.timestamp,
        (Auth::Ntlm(n), "username") => &mut n.username,
        (Auth::Ntlm(n), "password") => &mut n.password,
        (Auth::Ntlm(n), "ntlm-domain") => &mut n.domain,
        (Auth::Ntlm(n), "ntlm-ws") => &mut n.workstation,
        (Auth::OAuth2(o), "o2-auth-url") => &mut o.auth_url,
        (Auth::OAuth2(o), "o2-token-url") => &mut o.token_url,
        (Auth::OAuth2(o), "o2-client-id") => &mut o.client_id,
        (Auth::OAuth2(o), "o2-secret") => &mut o.client_secret,
        (Auth::OAuth2(o), "o2-scope") => &mut o.scope,
        (Auth::OAuth2(o), "username") => &mut o.username,
        (Auth::OAuth2(o), "password") => &mut o.password,
        (Auth::OAuth2(o), "o2-redirect") => &mut o.redirect_uri,
        _ => return None,
    })
}

type Pick = Rc<dyn Fn(&mut AuthForm, usize, &mut Window, &mut Context<AuthForm>)>;

/// A request's, folder's or environment's Auth tab: the type picked and its fields; the
/// egui edition's `auth_editor`.
pub struct AuthForm {
    salt: SharedString,
    pub auth: Auth,
    /// The kind of request ("" for a folder or an environment): narrows the types offered.
    method: String,
    inherited: Option<(Source, Auth)>,
    /// To find an OAuth 2.0 token by the grant parameters Send resolved.
    vars: HashMap<String, String>,
    fields: HashMap<&'static str, Field>,
    /// Secrets typed as a {{reference}}, shown unmasked.
    references: Vec<&'static str>,
    quiet: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AuthEvent> for AuthForm {}

impl AuthForm {
    pub fn new(salt: impl Into<SharedString>) -> Self {
        Self {
            salt: salt.into(),
            auth: Auth::Inherit,
            method: String::new(),
            inherited: None,
            vars: HashMap::new(),
            fields: HashMap::new(),
            references: Vec::new(),
            quiet: false,
            _subscriptions: Vec::new(),
        }
    }

    /// Shows `auth` for a `method` request under `inherited`, keeping the fields that
    /// already hold it.
    pub fn set(
        &mut self,
        auth: &Auth,
        method: &str,
        inherited: Option<&(Source, Auth)>,
        vars: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = self.auth == *auth
            && self.method == method
            && self.inherited.as_ref() == inherited
            && self.vars == vars;
        if same {
            return;
        }
        (self.auth, self.method) = (auth.clone(), method.to_owned());
        (self.inherited, self.vars) = (inherited.cloned(), vars);
        self.refresh(window, cx);
        cx.notify();
    }

    /// Puts `self.auth` into the fields it has.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quiet = true;
        for (key, field) in &self.fields {
            if let Some(text) = slot(&mut self.auth.clone(), key) {
                field.set(text, window, cx);
            }
        }
        self.quiet = false;
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(window, cx);
        cx.emit(AuthEvent::Changed);
        cx.notify();
    }

    fn id(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.salt).into()
    }

    /// The input of a field, for tests to type into.
    #[cfg(test)]
    pub fn field(&self, key: &str) -> Option<EntityId> {
        self.fields.get(key).map(Field::id)
    }

    #[cfg(test)]
    pub fn field_state(&self, key: &str) -> Option<Entity<InputState>> {
        match self.fields.get(key)? {
            Field::Line(state) => Some(state.clone()),
            Field::Code(_) => None,
        }
    }

    fn field_input(
        &mut self,
        key: &'static str,
        kind: Kind,
        hint: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.fields.contains_key(key) {
            let text = slot(&mut self.auth.clone(), key)
                .cloned()
                .unwrap_or_default();
            let hint = hint.to_owned();
            let field = match kind {
                Kind::Code(lang) => {
                    let state = cx.new(|cx| {
                        EditorState::new(window, cx)
                            .language(lang)
                            .line_number(false)
                            .placeholder(hint)
                            .default_value(text)
                    });
                    let sub = cx.subscribe_in(&state, window, move |this, state, e, _, cx| {
                        if let InputEvent::Change = e {
                            let text = state.read(cx).value().to_string();
                            this.typed(key, text, cx);
                        }
                    });
                    self._subscriptions.push(sub);
                    Field::Code(state)
                }
                _ => {
                    let reference = text.trim_start().starts_with("{{");
                    let masked = kind == Kind::Secret && !reference;
                    if kind == Kind::Secret && reference && !self.references.contains(&key) {
                        self.references.push(key);
                    }
                    let state = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(hint)
                            .masked(masked)
                            .default_value(text)
                    });
                    let sub = cx.subscribe_in(&state, window, move |this, state, e, window, cx| {
                        if let InputEvent::Change = e {
                            let text = state.read(cx).value().to_string();
                            if kind == Kind::Secret {
                                this.unmask_reference(key, &text, state, window, cx);
                            }
                            this.typed(key, text, cx);
                        }
                    });
                    self._subscriptions.push(sub);
                    Field::Line(state)
                }
            };
            self.fields.insert(key, field);
        }
        match (&self.fields[key], kind) {
            (Field::Code(state), _) => Editor::new(state).h(px(96.)).into_any_element(),
            (Field::Line(state), Kind::Secret) => {
                let reference = self.references.contains(&key);
                (Input::new(state).small())
                    .when(!reference, |i| i.mask_toggle())
                    .into_any_element()
            }
            (Field::Line(state), _) => Input::new(state).small().into_any_element(),
        }
    }

    /// A {{reference}} only names where the secret lives: shown, not masked.
    fn unmask_reference(
        &mut self,
        key: &'static str,
        text: &str,
        state: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reference = text.trim_start().starts_with("{{");
        if reference == self.references.contains(&key) {
            return;
        }
        match reference {
            true => self.references.push(key),
            false => self.references.retain(|k| *k != key),
        }
        state.update(cx, |s, cx| s.set_masked(!reference, window, cx));
    }

    fn typed(&mut self, key: &str, text: String, cx: &mut Context<Self>) {
        if self.quiet {
            return;
        }
        if let Some(slot) = slot(&mut self.auth, key) {
            *slot = text;
            cx.emit(AuthEvent::Changed);
            cx.notify();
        }
    }

    fn row(label: &str, control: impl IntoElement) -> Div {
        div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(130.))
                    .flex_none()
                    .pt_1()
                    .text_sm()
                    .child(label.to_owned()),
            )
            .child(div().flex_1().max_w(px(420.)).min_w_0().child(control))
    }

    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        rows: &mut Vec<Div>,
        key: &'static str,
        label: &str,
        hint: &str,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.field_input(key, kind, hint, window, cx);
        rows.push(Self::row(label, input));
    }

    /// A button opening a menu of `items`, the one checked shown on it.
    fn picker(
        &self,
        id: &str,
        shown: &str,
        items: Vec<(String, bool)>,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        Button::new(self.id(id))
            .outline()
            .small()
            .dropdown_caret(true)
            .label(shown.to_owned())
            .when(id == "kind", |b| b.w(px(180.)))
            .dropdown_menu(move |mut menu, _, _| {
                for (ix, (label, checked)) in items.iter().enumerate() {
                    let (this, pick) = (this.clone(), pick.clone());
                    let item = PopupMenuItem::new(label.clone())
                        .checked(*checked)
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| pick(this, ix, window, cx));
                        });
                    menu = menu.item(item);
                }
                menu
            })
    }

    /// Buttons side by side, one of them picked.
    fn choice(
        &self,
        id: &str,
        options: &[(&str, bool)],
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> Div {
        let buttons = options.iter().enumerate().map(|(ix, (label, on))| {
            let pick = pick.clone();
            Button::new((self.id(id), ix))
                .small()
                .outline()
                .selected(*on)
                .label(label.to_string())
                .on_click(cx.listener(move |this, _, window, cx| pick(this, ix, window, cx)))
        });
        div().flex().flex_wrap().gap_1().children(buttons)
    }

    fn check(
        &self,
        id: &str,
        label: &str,
        on: bool,
        set: fn(&mut Auth, bool),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(self.id(id))
            .label(label.to_owned())
            .checked(on)
            .on_click(cx.listener(move |this, on: &bool, window, cx| {
                set(&mut this.auth, *on);
                this.changed(window, cx);
            }))
    }

    fn kind_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let method = self.method.clone();
        let kinds: Vec<(&str, Auth)> = (forms::auth_kinds().into_iter())
            .filter(|(_, k)| forms::auth_offered(&method, k))
            .collect();
        let items = (kinds.iter())
            .map(|(l, k)| (l.to_string(), forms::same_kind(k, &self.auth)))
            .collect();
        let pick: Pick = Rc::new(move |this, ix, window, cx| {
            let kinds = (forms::auth_kinds().into_iter())
                .filter(|(_, k)| forms::auth_offered(&this.method, k));
            if let Some((_, kind)) = kinds.into_iter().nth(ix)
                && !forms::same_kind(&kind, &this.auth)
            {
                this.auth = kind;
                this.changed(window, cx);
            }
        });
        self.picker("kind", forms::auth_label(&self.auth), items, pick, cx)
    }

    fn fields_of(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        use Kind::*;
        let mut rows = Vec::new();
        let r = &mut rows;
        match self.auth.clone() {
            Auth::Inherit | Auth::None => {}
            Auth::Bearer { .. } => self.text(r, "token", t("Token"), "{{token}}", Text, window, cx),
            Auth::Basic { .. } | Auth::Digest { .. } => {
                self.text(r, "username", t("Username"), "", Text, window, cx);
                self.text(r, "password", t("Password"), "", Secret, window, cx);
            }
            Auth::AwsV4(_) => {
                let a = "{{aws_access_key}}";
                self.text(r, "aws-access", t("Access key"), a, Text, window, cx);
                self.text(r, "aws-secret", t("Secret key"), "", Secret, window, cx);
                self.text(r, "aws-region", t("Region"), "us-east-1", Text, window, cx);
                let s = "execute-api, s3, lambda…";
                self.text(r, "aws-service", t("Service"), s, Text, window, cx);
                let hint = t("temporary credentials only");
                self.text(r, "aws-session", t("Session token"), hint, Text, window, cx);
            }
            Auth::OAuth1(o) => {
                // Empty after some imports: shown as what signing falls back to.
                let shown = match o.signature_method.as_str() {
                    "" => "HMAC-SHA1",
                    m => m,
                };
                let items = (apitool_core::oauth1::METHODS.iter())
                    .map(|m| (m.to_string(), *m == shown))
                    .collect();
                let pick: Pick = Rc::new(|this, ix, window, cx| {
                    if let Auth::OAuth1(o) = &mut this.auth {
                        o.signature_method = apitool_core::oauth1::METHODS[ix].into();
                    }
                    this.changed(window, cx);
                });
                let picker = self.picker("oauth1-method", shown, items, pick, cx);
                r.push(Self::row(t("Signature"), picker));
                self.text(
                    r,
                    "o1-consumer-key",
                    t("Consumer key"),
                    "",
                    Text,
                    window,
                    cx,
                );
                match o.signature_method.starts_with("RSA") {
                    true => {
                        let hint = "{{private_key}} (PEM)";
                        self.text(
                            r,
                            "o1-private-key",
                            t("Private key"),
                            hint,
                            Text,
                            window,
                            cx,
                        )
                    }
                    false => {
                        let label = t("Consumer secret");
                        self.text(r, "o1-secret", label, "", Secret, window, cx)
                    }
                }
                let hint = t("empty for two-legged");
                self.text(r, "o1-token", t("Access token"), hint, Text, window, cx);
                self.text(
                    r,
                    "o1-token-secret",
                    t("Token secret"),
                    "",
                    Secret,
                    window,
                    cx,
                );
                self.text(r, "o1-realm", t("Realm"), t("optional"), Text, window, cx);
            }
            Auth::Jwt(j) => {
                let items = (apitool_core::jwt::ALGORITHMS.iter())
                    .map(|a| (a.to_string(), *a == j.alg()))
                    .collect();
                let pick: Pick = Rc::new(|this, ix, window, cx| {
                    if let Auth::Jwt(j) = &mut this.auth {
                        j.algorithm = apitool_core::jwt::ALGORITHMS[ix].into();
                    }
                    this.changed(window, cx);
                });
                let picker = self.picker("jwt-alg", j.alg(), items, pick, cx);
                r.push(Self::row(t("Algorithm"), picker));
                if j.alg().starts_with("HS") {
                    self.text(r, "jwt-secret", t("Secret"), "", Secret, window, cx);
                    let base64 = self.check(
                        "jwt-base64",
                        t("Secret is Base64"),
                        j.base64_secret,
                        |a, on| {
                            if let Auth::Jwt(j) = a {
                                j.base64_secret = on;
                            }
                        },
                        cx,
                    );
                    r.push(Self::row("", base64));
                } else {
                    let hint = t("{{private_key}} or -----BEGIN PRIVATE KEY-----…");
                    self.text(
                        r,
                        "jwt-key",
                        t("Private key"),
                        hint,
                        Code("text"),
                        window,
                        cx,
                    );
                }
                // In the token's order: its header, then its claims.
                let hint = r#"{"kid": "key-1"}"#;
                self.text(r, "jwt-header", t("Header"), hint, Code("json"), window, cx);
                self.text(r, "jwt-payload", t("Payload"), "", Code("json"), window, cx);
                let options = [(t("Header"), !j.in_query), (t("Query params"), j.in_query)];
                let pick: Pick = Rc::new(|this, ix, window, cx| {
                    if let Auth::Jwt(j) = &mut this.auth {
                        j.in_query = ix == 1;
                    }
                    this.changed(window, cx);
                });
                r.push(Self::row(
                    t("Add to"),
                    self.choice("jwt-in", &options, pick, cx),
                ));
                match j.in_query {
                    false => self.text(r, "jwt-prefix", t("Prefix"), "Bearer", Text, window, cx),
                    true => self.text(r, "jwt-param", t("Parameter"), "token", Text, window, cx),
                }
            }
            Auth::Hawk(h) => {
                self.text(r, "hawk-id", t("Auth ID"), "", Text, window, cx);
                self.text(r, "hawk-key", t("Auth key"), "", Secret, window, cx);
                let shown = match h.algorithm.as_str() {
                    "" => "sha256",
                    a => a,
                };
                let items = (apitool_core::hawk::ALGORITHMS.iter())
                    .map(|a| (a.to_string(), *a == shown))
                    .collect();
                let pick: Pick = Rc::new(|this, ix, window, cx| {
                    if let Auth::Hawk(h) = &mut this.auth {
                        h.algorithm = apitool_core::hawk::ALGORITHMS[ix].into();
                    }
                    this.changed(window, cx);
                });
                let picker = self.picker("hawk-alg", shown, items, pick, cx);
                r.push(Self::row(t("Algorithm"), picker));
                let (optional, send) = (t("optional"), t("random on each Send"));
                self.text(r, "hawk-user", t("User"), optional, Text, window, cx);
                self.text(r, "hawk-nonce", t("Nonce"), send, Text, window, cx);
                self.text(r, "hawk-ext", t("Extra data"), optional, Text, window, cx);
                self.text(r, "hawk-app", t("App"), optional, Text, window, cx);
                self.text(r, "hawk-dlg", t("Delegation"), optional, Text, window, cx);
                let now = t("now on each Send");
                self.text(r, "hawk-ts", t("Timestamp"), now, Text, window, cx);
                let hash = self.check(
                    "hawk-hash",
                    t("Include payload hash"),
                    h.payload_hash,
                    |a, on| {
                        if let Auth::Hawk(h) = a {
                            h.payload_hash = on;
                        }
                    },
                    cx,
                );
                r.push(Self::row("", hash));
            }
            Auth::EdgeGrid(_) => {
                self.text(
                    r,
                    "eg-access",
                    t("Access token"),
                    "akab-…",
                    Text,
                    window,
                    cx,
                );
                self.text(
                    r,
                    "eg-client",
                    t("Client token"),
                    "akab-…",
                    Text,
                    window,
                    cx,
                );
                self.text(r, "eg-secret", t("Client secret"), "", Secret, window, cx);
                let hint = t("optional: the host to sign, if not the URL's");
                self.text(r, "eg-base", t("Base URL"), hint, Text, window, cx);
                let hint = "X-Header-1, X-Header-2";
                self.text(
                    r,
                    "eg-headers",
                    t("Headers to sign"),
                    hint,
                    Text,
                    window,
                    cx,
                );
                self.text(r, "eg-max", t("Max body"), "131072", Text, window, cx);
                let send = t("random on each Send");
                self.text(r, "eg-nonce", t("Nonce"), send, Text, window, cx);
                let now = t("now on each Send");
                self.text(r, "eg-ts", t("Timestamp"), now, Text, window, cx);
            }
            Auth::Ntlm(_) => {
                self.text(
                    r,
                    "username",
                    t("Username"),
                    "DOMAIN\\user",
                    Text,
                    window,
                    cx,
                );
                self.text(r, "password", t("Password"), "", Secret, window, cx);
                let optional = t("optional");
                self.text(r, "ntlm-domain", t("Domain"), optional, Text, window, cx);
                self.text(r, "ntlm-ws", t("Workstation"), optional, Text, window, cx);
            }
            Auth::ApiKey { in_query, .. } => {
                self.text(r, "key", t("Key"), "X-API-Key", Text, window, cx);
                self.text(r, "value", t("Value"), "{{api_key}}", Text, window, cx);
                let options = [(t("Header"), !in_query), (t("Query params"), in_query)];
                let pick: Pick = Rc::new(|this, ix, window, cx| {
                    if let Auth::ApiKey { in_query, .. } = &mut this.auth {
                        *in_query = ix == 1;
                    }
                    this.changed(window, cx);
                });
                r.push(Self::row(
                    t("Add to"),
                    self.choice("apikey-in", &options, pick, cx),
                ));
            }
            Auth::OAuth2(o) => {
                let grants = [
                    (Grant::ClientCredentials, t("Client credentials")),
                    (Grant::Password, t("Password")),
                    (Grant::AuthorizationCode, t("Authorization code")),
                    (Grant::Implicit, t("Implicit")),
                ];
                let options: Vec<(&str, bool)> =
                    (grants.iter()).map(|(g, l)| (*l, *g == o.grant)).collect();
                let pick: Pick = Rc::new(move |this, ix, window, cx| {
                    if let Auth::OAuth2(o) = &mut this.auth {
                        o.grant = grants[ix].0;
                    }
                    this.changed(window, cx);
                });
                r.push(Self::row(
                    t("Grant"),
                    self.choice("grant", &options, pick, cx),
                ));
                let browser = matches!(o.grant, Grant::AuthorizationCode | Grant::Implicit);
                let implicit = o.grant == Grant::Implicit;
                if browser {
                    let hint = "https://login.example.com/oauth2/authorize";
                    self.text(r, "o2-auth-url", t("Auth URL"), hint, Text, window, cx);
                }
                // The implicit grant has no token request, so nothing to send these to.
                if !implicit {
                    let hint = "https://login.example.com/oauth2/token";
                    self.text(r, "o2-token-url", t("Token URL"), hint, Text, window, cx);
                }
                self.text(r, "o2-client-id", t("Client ID"), "", Text, window, cx);
                if !implicit {
                    self.text(r, "o2-secret", t("Client secret"), "", Secret, window, cx);
                    // Some providers take the client one way only.
                    let options = [
                        (t("In the body"), !o.basic_auth),
                        (t("Basic Auth header"), o.basic_auth),
                    ];
                    let pick: Pick = Rc::new(|this, ix, window, cx| {
                        if let Auth::OAuth2(o) = &mut this.auth {
                            o.basic_auth = ix == 1;
                        }
                        this.changed(window, cx);
                    });
                    let choice = self.choice("client-auth", &options, pick, cx);
                    r.push(Self::row(t("Client authentication"), choice));
                }
                let hint = t("optional, space separated");
                self.text(r, "o2-scope", t("Scope"), hint, Text, window, cx);
                if o.grant == Grant::Password {
                    self.text(r, "username", t("Username"), "", Text, window, cx);
                    self.text(r, "password", t("Password"), "", Secret, window, cx);
                }
                if browser {
                    let hint = t("http://127.0.0.1:<any free port>/callback");
                    self.text(r, "o2-redirect", t("Redirect URI"), hint, Text, window, cx);
                }
            }
        }
        rows
    }

    /// The token Send keeps for an OAuth 2.0 grant: how long it lasts, Copy and Forget.
    fn token_row(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let Auth::OAuth2(o) = &self.auth else {
            return None;
        };
        let (key, token, line) = forms::oauth2_token(o, &self.vars)?;
        Some(
            div()
                .id(self.id("token"))
                .flex()
                .items_center()
                .gap_1()
                .text_sm()
                .child(line)
                .child(
                    Button::new(self.id("token-copy"))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Copy)
                        .tooltip(t("Copy"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(token.clone()))
                        }),
                )
                .child(
                    Button::new(self.id("token-forget"))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip(t("The next Send signs in from the start"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            apitool_core::auth::forget(&key);
                            cx.emit(AuthEvent::Changed);
                            cx.notify();
                        })),
                ),
        )
    }

    fn note(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let note = div().text_sm().text_color(muted);
        if let Some(text) = forms::auth_note(&self.auth) {
            return note.child(div().test_text(text).child(text));
        }
        let (says, link) = forms::inherited_auth(self.inherited.as_ref());
        // From a request only: a folder's or an environment's has edits of its own that
        // going to where its parent's is set would leave behind.
        let link = link.filter(|_| !self.method.is_empty());
        note.flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(says)
            .when_some(link, |row, link| {
                row.child(
                    Button::new(self.id("source"))
                        .link()
                        .small()
                        .label(link)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AuthEvent::Follow))),
                )
            })
    }
}

impl Render for AuthForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.kind_picker(cx);
        let rows = self.fields_of(window, cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(picker)
            .children(rows)
            .children(self.token_row(cx))
            .child(self.note(cx))
    }
}

impl crate::window::ApiWindow {
    pub(crate) fn auth_event(
        &mut self,
        form: &Entity<AuthForm>,
        event: &AuthEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AuthEvent::Changed => {
                let auth = form.read(cx).auth.clone();
                if let Some(open) = &mut self.wb.open {
                    open.draft.auth = auth;
                }
                // A token forgotten here leaves the workspace too.
                self.wb.save_tokens();
            }
            AuthEvent::Follow => {
                self.wb.open_auth_source();
                self.sync(window, cx);
            }
        }
        cx.notify();
    }
}
