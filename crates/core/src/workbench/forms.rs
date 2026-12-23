//! What a request's Auth, Scripts, Settings, Docs and Examples tabs offer and say,
//! whichever toolkit draws them.

use std::collections::HashMap;

use crate::i18n::{n_, t, tf};
use crate::model::{self, Auth, Example, Grant, Inherited, OAuth2, Settings, Source};
use crate::workbench::editor::source_label;

/// The auth types, by the name the picker shows, each as picking it starts it.
pub fn auth_kinds() -> [(&'static str, Auth); 13] {
    let (user, pass) = (String::new, String::new);
    [
        (t("Inherit from parent"), Auth::Inherit),
        (t("No auth"), Auth::None),
        (t("Bearer token"), Auth::Bearer { token: user() }),
        (
            t("Basic auth"),
            Auth::Basic {
                username: user(),
                password: pass(),
            },
        ),
        (
            t("Digest auth"),
            Auth::Digest {
                username: user(),
                password: pass(),
            },
        ),
        (t("OAuth 2.0"), Auth::OAuth2(model::OAuth2::default())),
        (
            t("API key"),
            Auth::ApiKey {
                key: user(),
                value: pass(),
                in_query: false,
            },
        ),
        (t("AWS Signature"), Auth::AwsV4(model::AwsV4::default())),
        (
            t("OAuth 1.0"),
            Auth::OAuth1(model::OAuth1 {
                signature_method: "HMAC-SHA1".into(),
                consumer_key: user(),
                consumer_secret: pass(),
                ..Default::default()
            }),
        ),
        (
            t("JWT Bearer"),
            Auth::Jwt(model::Jwt {
                algorithm: "HS256".into(),
                secret: pass(),
                payload: model::JWT_CLAIMS.into(),
                ..Default::default()
            }),
        ),
        (
            t("Hawk"),
            Auth::Hawk(model::Hawk {
                algorithm: "sha256".into(),
                ..Default::default()
            }),
        ),
        (
            t("Akamai EdgeGrid"),
            Auth::EdgeGrid(model::EdgeGrid::default()),
        ),
        (t("NTLM"), Auth::Ntlm(model::Ntlm::default())),
    ]
}

pub fn same_kind(a: &Auth, b: &Auth) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// The picker's name for `auth`'s type.
pub fn auth_label(auth: &Auth) -> &'static str {
    (auth_kinds().into_iter())
        .find(|(_, k)| same_kind(k, auth))
        .map_or("", |(l, _)| l)
}

/// Whether a `method` request can send `kind` ("" for a folder or an environment: any).
/// MQTT signs in with a username and password and nothing else; Digest and NTLM answer
/// an HTTP challenge, which a stream or a gRPC call never gets to see.
pub fn auth_offered(method: &str, kind: &Auth) -> bool {
    match method {
        "MQTT" => matches!(kind, Auth::Inherit | Auth::None | Auth::Basic { .. }),
        // A token too; a credentials file or an NKey is in its Settings.
        "NATS" => matches!(
            kind,
            Auth::Inherit | Auth::None | Auth::Basic { .. } | Auth::Bearer { .. }
        ),
        m if model::is_streaming(m) || m == "GRPC" => {
            !matches!(kind, Auth::Digest { .. } | Auth::Ntlm(_))
        }
        _ => true,
    }
}

/// What "Inherit from parent" sends, and the link to the page that sets it.
pub fn inherited_auth(inherited: Option<&(Source, Auth)>) -> (String, Option<&'static str>) {
    let Some((from, auth)) = inherited else {
        return (
            t("Nothing above sets auth, so none is sent.").to_owned(),
            None,
        );
    };
    let says = tf(
        "Uses {} from {}.",
        &[&auth_label(auth), &source_label(from)],
    );
    let link = match from {
        Source::Folder(f) if f.contains('/') => t("Folder settings…"),
        Source::Folder(_) => t("Collection settings…"),
        Source::Environment(_) => t("Environment settings…"),
        Source::Globals => t("Globals…"),
    };
    (says, Some(link))
}

/// The note under an auth type's fields; None for Inherit (see `inherited_auth`).
pub fn auth_note(auth: &Auth) -> Option<&'static str> {
    Some(match auth {
        Auth::Inherit => return None,
        Auth::None => t("Sent without credentials, whatever is set above."),
        Auth::OAuth2(o) if o.grant == Grant::AuthorizationCode => t(
            "Send opens your browser to sign in (with PKCE); the token is then reused until \
             it expires or is rejected. Register the redirect URI with the provider; the \
             client secret is only for confidential clients.",
        ),
        Auth::OAuth2(o) if o.grant == Grant::Implicit => t(
            "Send opens your browser to sign in; the provider hands the token straight back \
             to this machine. It is reused until it expires or is rejected, then you sign in \
             again (the implicit grant has no refresh tokens).",
        ),
        Auth::OAuth2(_) => {
            t("The token is fetched on Send and reused until it expires or is rejected.")
        }
        Auth::OAuth1(_) => t(
            "Each Send is signed over its method, URL, query and form body with a fresh \
             nonce and timestamp. Get the access token from the provider's sign-in flow \
             first and paste it here.",
        ),
        Auth::Jwt(_) => t(
            "Signed on each Send and sent as Authorization: Bearer. Variables work in the \
             payload ({{$timestamp}} for iat); keep the secret in a secret environment.",
        ),
        Auth::AwsV4(_) => t(
            "Each Send is signed over its URL, headers and body. A signature lasts 15 \
             minutes, so a copied snippet stops working after that. A body streamed from a \
             file is sent as UNSIGNED-PAYLOAD, which S3 accepts.",
        ),
        Auth::Hawk(_) => t(
            "Each Send is signed over its method, URL and host with a fresh nonce and \
             timestamp; the payload hash adds the body and its content type. A body \
             streamed from a file isn't hashed.",
        ),
        Auth::EdgeGrid(_) => t(
            "Each Send is signed over its method, URL, the headers to sign and a POST's \
             body (up to max body) with a fresh nonce and timestamp. The tokens and host \
             are in your .edgerc.",
        ),
        Auth::Ntlm(_) => t(
            "Send signs in with NTLMv2 over HTTP/1.1: a challenge and answer on one \
             connection, so the body goes twice. Through a proxy only https:// URLs work \
             (a plain HTTP proxy may switch connections), and servers that only offer \
             Kerberos aren't supported.",
        ),
        _ => t("Tip: use {{variables}} from a secret environment so credentials never reach git."),
    })
}

/// The token Send keeps for `o`, looked up as Send stores it (by the grant parameters
/// resolved with `vars`): the key to forget it by, the token, and what the tab says of it.
pub fn oauth2_token(
    o: &OAuth2,
    vars: &HashMap<String, String>,
) -> Option<(OAuth2, String, String)> {
    let mut missing = Vec::new();
    let mut r = |s: &str| model::resolve(s, vars, &mut missing);
    let key = OAuth2 {
        grant: o.grant,
        token_url: r(&o.token_url),
        client_id: r(&o.client_id),
        scope: r(&o.scope),
        username: r(&o.username),
        ..Default::default()
    };
    let (token, left) = crate::auth::token_status(&key)?;
    let line = match left.is_zero() {
        true => t("The token has expired; Send gets a new one.").to_owned(),
        false => {
            let chars: Vec<char> = token.chars().collect();
            let short = match chars.len() > 16 {
                true => format!(
                    "{}…{}",
                    String::from_iter(&chars[..8]),
                    String::from_iter(&chars[chars.len() - 4..])
                ),
                false => token.clone(),
            };
            let mins = left.as_secs().div_ceil(60).to_string();
            tf("Token {}, expires in {} min", &[&short, &mins])
        }
    };
    Some((key, token, line))
}

/// Which Settings rows a `method` request's client uses, each kind getting what its
/// client uses and no more; "*" (a folder or an environment) has every kind's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SettingRows {
    pub all: bool,
    pub http: bool,
    pub sse: bool,
    pub ws: bool,
    pub grpc: bool,
    /// MQTT's connection rows, which NATS has too.
    pub mqtt: bool,
    pub nats: bool,
}

/// A number field's text, when it isn't a whole number from `min` to `max`: what to type.
pub fn number_error(text: &str, min: u64, max: u64) -> Option<String> {
    match text.trim().parse::<u64>() {
        Ok(n) if (min..=max).contains(&n) => None,
        _ => Some(tf("Enter a whole number from {} to {}", &[&min, &max])),
    }
}

/// What a number field takes, under its hint.
pub fn number_range(min: u64, max: u64, unit: &str) -> String {
    let range = tf("Whole number, {} to {}", &[&min, &max]);
    match unit {
        "" => range,
        unit => format!("{range} {unit}"),
    }
}

/// The Reconnection attempts picker's choices; a limited count starts at 3.
pub fn reconnect_choices() -> [(&'static str, u32); 3] {
    [
        (t("Never"), 0),
        (t("Limited"), 3),
        (t("Always"), model::RECONNECT_ALWAYS),
    ]
}

/// What backing off does, with where these settings stop it.
pub fn backoff_hint(s: &model::Settings) -> String {
    tf(
        "Doubles the interval each time in a row, up to {} s, then cuts it at random by up to half: a server in trouble isn't hit again and again",
        &[&s.reconnect_most().as_secs()],
    )
}

pub fn reconnect_choice(attempts: u32) -> usize {
    match attempts {
        0 => 0,
        model::RECONNECT_ALWAYS => 2,
        _ => 1,
    }
}

impl SettingRows {
    /// WebSocket's own ping; Socket.IO and GraphQL have their protocols'.
    pub fn pings(method: &str) -> bool {
        matches!(method, "*" | "WS")
    }

    pub fn of(method: &str) -> Self {
        let all = method == "*";
        let (sse, grpc, mqtt) = (method == "SSE", method == "GRPC", method == "MQTT");
        // A NATS connection has MQTT's rows less the message size, which its server sets.
        let nats = method == "NATS";
        let (sse, grpc, mqtt) = (all || sse, all || grpc, all || mqtt || nats);
        // A WebSocket handshake is HTTP/1.1, as gRPC is HTTP/2, whatever is picked.
        let ws = all || matches!(method, "WS" | "SOCKETIO");
        let http = all || !(sse || grpc || mqtt || ws);
        SettingRows {
            all,
            http,
            sse,
            ws,
            grpc,
            mqtt,
            nats,
        }
    }

    /// The timeout row's name and hint, as each kind's client takes it.
    pub fn timeout(method: &str) -> (&'static str, &'static str) {
        match method {
            "WS" | "SOCKETIO" => (
                t("Handshake timeout"),
                t("How long connecting may take; 0 uses the network settings' timeout"),
            ),
            "MQTT" | "NATS" => (
                t("Connect timeout"),
                t("How long connecting may take; 0 uses the network settings' timeout"),
            ),
            "SSE" => (
                t("Response timeout"),
                t("How long the server may take to start the stream; 0 waits as long as it takes"),
            ),
            "GRPC" => (
                t("Deadline"),
                t(
                    "The call fails past it; 0 uses the network settings' timeout, or none for a stream",
                ),
            ),
            _ => (t("Timeout"), t("0 uses the network settings' timeout")),
        }
    }

    /// What a timeout of 0 means.
    pub fn timeout_default(&self, default_timeout_secs: u64) -> String {
        match self.sse && !self.all {
            true => t("None").to_owned(),
            false => tf("Default ({} s)", &[&default_timeout_secs]),
        }
    }

    /// What a maximum message size of 0 means: each kind has its own; a folder's applies
    /// to all of them.
    pub fn max_message_default(&self, method: &str) -> String {
        let own = match method {
            "GRPC" => crate::http::MAX_BODY,
            "MQTT" => crate::mqtt::MAX_PACKET,
            _ => crate::stream::WS_MAX_MESSAGE,
        };
        match self.all {
            true => t("Default").to_owned(),
            false => tf("Default ({} MB)", &[&(own >> 20)]),
        }
    }
}

/// What follows a Settings row's name: whether its value is set here, and how to give it
/// back to the level above, or which level above set it.
#[derive(Clone, PartialEq, Debug)]
pub enum SettingMark {
    /// Set here; the text names what resetting it goes back to.
    Here(String),
    From(String),
    None,
}

/// The mark of the row editing `fields` of `own`, under `inherited`.
pub fn setting_mark(own: &Settings, inherited: &Inherited, fields: &[&str]) -> SettingMark {
    let from = (fields.iter()).find_map(|f| inherited.settings_from.get(*f));
    if fields.iter().any(|f| own.owns(f)) {
        return SettingMark::Here(match from {
            Some(from) => tf("Set here. Use the value from {}", &[&source_label(from)]),
            None => t("Set here. Reset to the default").to_owned(),
        });
    }
    match from {
        Some(from) => SettingMark::From(tf("from {}", &[&source_label(from)])),
        None => SettingMark::None,
    }
}

/// The button under a Settings tab: with settings from above, what's set here goes and
/// theirs apply.
pub fn reset_label(inherited: &Inherited) -> &'static str {
    match inherited.settings_from.is_empty() {
        true => t("Reset to defaults"),
        false => t("Use the inherited settings"),
    }
}

/// Offered, not shown in the box: grey text there read as a script already set.
pub const PRE_TEMPLATE: &str = n_(
    "// Runs before the request is sent.\n// pm.request, pm.environment, pm.variables, console.log",
);
pub const POST_TEMPLATE: &str = n_(
    "// Runs after the response arrives.\n// pm.test(name, fn), pm.expect(...), pm.response.json()",
);

pub const PRE_SNIPPETS: &[(&str, &str)] = &[
    (
        n_("Set a request header"),
        "pm.request.headers.upsert({ key: \"X-Request-Id\", value: Date.now() });\n",
    ),
    (
        n_("Set an environment variable"),
        "pm.environment.set(\"timestamp\", Date.now());\n",
    ),
    (
        n_("Log a variable"),
        "console.log(pm.environment.get(\"host\"));\n",
    ),
    (
        n_("Put a cookie in the jar"),
        "pm.cookies.jar().set(\"https://\" + pm.environment.get(\"host\"), \"session\", \"abc\");\n",
    ),
    (
        n_("Fetch a token first"),
        "pm.sendRequest({\n    url: pm.variables.replaceIn(\"{{baseUrl}}/token\"),\n    method: \"POST\",\n    body: { mode: \"raw\", raw: { id: pm.environment.get(\"clientId\") }, options: { raw: { language: \"json\" } } }\n}, function (err, res) {\n    if (err) throw err;\n    pm.environment.set(\"token\", res.json().token);\n});\n",
    ),
];

pub const POST_SNIPPETS: &[(&str, &str)] = &[
    (
        n_("Status code is 200"),
        "pm.test(\"Status code is 200\", function () {\n    pm.response.to.have.status(200);\n});\n",
    ),
    (
        n_("Response time is below 500 ms"),
        "pm.test(\"Response time is below 500 ms\", function () {\n    pm.expect(pm.response.responseTime).to.be.below(500);\n});\n",
    ),
    (
        n_("JSON body has a property"),
        "pm.test(\"Body has id\", function () {\n    const json = pm.response.json();\n    pm.expect(json).to.have.property(\"id\");\n});\n",
    ),
    (
        n_("Body matches a JSON schema"),
        "const schema = {\n    type: \"object\",\n    required: [\"id\"],\n    properties: {\n        id: { type: \"integer\" }\n    }\n};\npm.test(\"Body matches the schema\", function () {\n    pm.response.to.have.jsonSchema(schema);\n});\n",
    ),
    (
        n_("Header is present"),
        "pm.test(\"Content-Type is present\", function () {\n    pm.response.to.have.header(\"Content-Type\");\n});\n",
    ),
    (
        n_("Cookie is set"),
        "pm.test(\"Session cookie is set\", function () {\n    pm.expect(pm.cookies.has(\"session\")).to.be.true;\n});\n",
    ),
    (
        n_("Save a JSON value to the environment"),
        "pm.environment.set(\"token\", pm.response.json().token);\n",
    ),
];

/// `code` after what the script has, a blank line between.
pub fn add_code(script: &mut String, code: &str) {
    if !script.is_empty() {
        if !script.ends_with('\n') {
            script.push('\n');
        }
        script.push('\n');
    }
    script.push_str(code);
}

/// Offered, not shown in the box: grey text there read as docs already written.
pub const DOCS_TEMPLATE: &str = n_("## What it's for\n\n## When to use it\n\n## What comes back\n");

/// An example's heading: one saved from a response is named "200 OK", the status once,
/// not "200 · 200 OK".
pub fn example_title(ex: &Example) -> String {
    let status = ex.status.to_string();
    match ex.name.starts_with(&status) {
        true => ex.name.clone(),
        false => format!("{status} · {}", ex.name),
    }
}
