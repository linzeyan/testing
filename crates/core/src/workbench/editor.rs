//! The request editor's text forms: bulk edit, GraphQL variable lines, inherited sources, gRPC methods, export formats.

use std::collections::HashMap;
use std::path::Path;

use crate::graphql;
use crate::i18n::{fill, n_, t, tf};
use crate::model::{self, KeyValue, Request, Source};
use crate::store::Workspace;
use crate::stream;

/// The stream composer's box. Not the session's: it's there before Connect, and what's
/// typed stays across connections.
#[derive(Default)]
pub struct Compose {
    pub text: String,
    /// WebSocket: the box sent as text (0), or as the bytes it spells in Base64 (1) or
    /// hex (2).
    pub encoding: usize,
    /// Socket.IO: the event `text` is the one argument of; empty, `text` names it itself.
    pub event: String,
    /// Socket.IO: the server is asked to acknowledge it.
    pub ack: bool,
    /// Why the last Send didn't go: under the box, not in the status bar far away.
    pub error: String,
}

/// GraphQL schema explorer: one schema at a time, remembered across requests because
/// requests to the same API share it.
#[derive(Default)]
pub struct Explorer {
    pub url: String,
    pub schema: Option<Result<graphql::Schema, String>>,
    pub loading: bool,
    pub filter: String,
    /// A clicked root field starts the query over, instead of joining it (kept in the
    /// workspace state).
    pub replace: bool,
    /// Variables as JSON text instead of the form.
    pub vars_json: bool,
    /// Variables and fields added start empty, not random (kept in the workspace state).
    pub blank: bool,
}

/// What a folder's requests can be copied or exported as, under Copy as and Export.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Markdown,
    OpenApi,
    Postman,
    Insomnia,
    Har,
    Curl,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Markdown,
        Format::OpenApi,
        Format::Postman,
        Format::Insomnia,
        Format::Har,
        Format::Curl,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Format::Markdown => "Markdown",
            Format::OpenApi => "OpenAPI",
            Format::Postman => t("Postman collection"),
            Format::Insomnia => "Insomnia",
            Format::Har => "HAR",
            Format::Curl => "cURL",
        }
    }

    /// The file it's saved as for `name`, and the save dialog's filter.
    pub fn file(self, name: &str) -> (String, (&'static str, &'static [&'static str])) {
        match self {
            Format::Markdown => (format!("{name}.md"), ("Markdown", &["md"])),
            Format::OpenApi => (
                format!("{name}.yaml"),
                ("OpenAPI", &["yaml", "yml", "json"]),
            ),
            Format::Postman => (
                format!("{name}.postman_collection.json"),
                ("Postman", &["json"]),
            ),
            Format::Insomnia => (format!("{name}.insomnia.json"), ("Insomnia", &["json"])),
            Format::Har => (format!("{name}.har"), ("HAR", &["har", "json"])),
            Format::Curl => (format!("{name}.sh"), ("cURL", &["sh", "txt"])),
        }
    }

    /// The requests under `dir` as the file `file` holds them (OpenAPI's extension picks
    /// YAML or JSON), and what was left out, said after what was done; empty if nothing.
    /// HAR and cURL are requests as sent: `vars` are the globals and the environment's.
    pub fn text(
        self,
        ws: &Workspace,
        dir: &Path,
        file: &Path,
        vars: (
            &HashMap<String, String>,
            &HashMap<String, String>,
            Option<&str>,
        ),
    ) -> Result<(String, String), String> {
        let (text, left, why) = match self {
            Format::Markdown | Format::OpenApi => {
                let (text, left) = crate::docs::for_file(ws, dir, file)?;
                let why = t(
                    "; left out {} it can't describe: streams, gRPC, or a second request to the same method and path",
                );
                (text, left, why)
            }
            Format::Postman => {
                let (text, _, left) = crate::postman::collection(ws, dir)?;
                let why = t("; left out {} WebSocket/SSE/gRPC, which collections can't hold");
                (text, left, why)
            }
            Format::Insomnia => {
                let (text, left) = crate::insomnia::export(ws, dir)?;
                let why = t(
                    "; left out {} SSE, gRPC, MQTT or Socket.IO requests, which Insomnia can't hold",
                );
                (text, left, why)
            }
            Format::Har | Format::Curl => {
                let (globals, env, name) = vars;
                let (text, left) = match self {
                    Format::Har => crate::codegen::har(ws, dir, globals, (env, name))?,
                    _ => crate::codegen::curl_script(ws, dir, globals, (env, name))?,
                };
                let why = t("; left out {} streams and gRPC requests, which it can't hold");
                (text, left, why)
            }
        };
        let left = match left {
            0 => String::new(),
            n => fill(why, &[&n]),
        };
        Ok((text, left))
    }
}

/// Postman's bulk format: `key: value` per line, `//` in front of a disabled one.
pub fn to_bulk(rows: &[KeyValue]) -> String {
    let line = |r: &KeyValue| {
        let off = if r.enabled { "" } else { "//" };
        format!("{off}{}: {}", r.key, r.value)
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Descriptions aren't in the text, so each line keeps the one its key had.
pub fn from_bulk(text: &str, old: &[KeyValue]) -> Vec<KeyValue> {
    let mut used = vec![false; old.len()];
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    lines
        .map(|line| {
            let (enabled, line) = match line.strip_prefix("//") {
                Some(rest) => (false, rest.trim_start()),
                None => (true, line),
            };
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            let mut row = KeyValue::new(key.trim(), value.trim());
            row.enabled = enabled;
            if let Some(i) = (0..old.len()).find(|&i| !used[i] && old[i].key == row.key) {
                used[i] = true;
                row.description = old[i].description.clone();
            }
            row
        })
        .collect()
}

/// A row of the variables form: a variable, or a field of the input object it holds.
pub struct VarLine {
    /// The variable's name, then the fields down to this one.
    pub path: Vec<String>,
    pub ty: String,
    pub default: Option<String>,
    pub required: bool,
    /// Declared by the query, or a field of its input type.
    pub known: bool,
    /// Its JSON text; None when it isn't in the value.
    pub raw: Option<String>,
    /// A field: whether it's sent. None for a variable.
    pub ticked: Option<bool>,
    /// An input object, its fields the rows that follow.
    pub fields: bool,
}

impl VarLine {
    pub fn unknown(path: Vec<String>, why: &str, raw: &str) -> VarLine {
        VarLine {
            ticked: (path.len() > 1).then_some(true),
            path,
            ty: why.to_owned(),
            default: None,
            required: false,
            known: false,
            raw: Some(raw.to_owned()),
            fields: false,
        }
    }
}

/// `line`, then when it holds an input object, a row for each of its fields: all of them,
/// the ones in its value ticked and opened in turn. An unticked field stays closed, so a
/// type that holds itself (`not: Filter`) goes only as deep as the value does.
pub fn var_lines(out: &mut Vec<VarLine>, schema: Option<&graphql::Schema>, mut line: VarLine) {
    // One input object, not a list of them: a list is typed as JSON.
    let fields = (schema.filter(|_| line.known && line.ticked != Some(false)))
        .filter(|s| !line.ty.starts_with('[') && s.is_input(&line.ty))
        .and_then(|s| s.fields_of(line.ty.trim_end_matches('!')));
    let raw = line.raw.as_deref().filter(|r| *r != "null");
    // A `{{variable}}` for the whole input is typed, not ticked.
    let members = graphql::members(raw.unwrap_or_default());
    let (Some(fields), Some(members)) = (fields, members) else {
        return out.push(line);
    };
    line.fields = true;
    let path = line.path.clone();
    out.push(line);
    let below = |name: &str| [&path[..], &[name.to_owned()]].concat();
    for f in fields {
        let raw = members.iter().find(|m| m.0 == f.name).map(|m| m.1.clone());
        let field = VarLine {
            path: below(&f.name),
            ty: f.ty.clone(),
            default: None,
            required: f.ty.ends_with('!'),
            known: true,
            ticked: Some(raw.is_some()),
            raw,
            fields: false,
        };
        var_lines(out, schema, field);
    }
    for (name, raw) in &members {
        if !fields.iter().any(|f| f.name == *name) {
            out.push(VarLine::unknown(below(name), t("not in its type"), raw));
        }
    }
}

/// The variables form's rows: a row for each variable the query declares (and its input
/// object's fields), then a row for each member it doesn't declare, to edit or remove.
/// None when `variables` isn't a JSON object.
pub fn form_lines(
    query: &str,
    variables: &str,
    schema: Option<&graphql::Schema>,
) -> Option<Vec<VarLine>> {
    let members = graphql::members(variables)?;
    let declared = graphql::declared(query);
    let raw_of = |name: &str| members.iter().find(|m| m.0 == name).map(|m| m.1.clone());
    let mut lines = Vec::new();
    for d in &declared {
        let line = VarLine {
            path: vec![d.name.clone()],
            ty: d.ty.clone(),
            default: d.default.clone(),
            required: d.required(),
            known: true,
            raw: raw_of(&d.name),
            ticked: None,
            fields: false,
        };
        var_lines(&mut lines, schema, line);
    }
    for (name, raw) in &members {
        if !declared.iter().any(|d| d.name == *name) {
            lines.push(VarLine::unknown(
                vec![name.clone()],
                t("not in the query"),
                raw,
            ));
        }
    }
    Some(lines)
}

impl VarLine {
    /// How the form takes this row's value.
    pub fn input(&self, schema: Option<&graphql::Schema>) -> graphql::Input {
        match self.known {
            true => graphql::Input::of(&self.ty, schema),
            false => graphql::Input::Json,
        }
    }

    /// A value of its type: random when `random`, else empty.
    pub fn sample(&self, schema: Option<&graphql::Schema>, random: bool) -> serde_json::Value {
        let name = &self.path[self.path.len() - 1];
        schema.map_or(serde_json::Value::Null, |s| {
            s.sample(name, &self.ty, random)
        })
    }

    /// The JSON text `typed` stores. A ticked field cleared stays sent, as an empty
    /// string or a null: unticking is what leaves it out.
    pub fn stored(&self, input: &graphql::Input, typed: &str) -> Option<String> {
        match (input.stored(typed), self.path.len() == 1) {
            (None, false) if *input == graphql::Input::Text => Some("\"\"".into()),
            (None, false) => Some("null".into()),
            (value, _) => value,
        }
    }
}

/// Where an inherited value is set, in the app's words: a top folder is a collection.
pub fn source_label(from: &Source) -> String {
    match from {
        Source::Globals => t("the globals").to_owned(),
        Source::Environment(name) => tf("environment \"{}\"", &[name]),
        Source::Folder(name) if !name.contains('/') => tf("collection \"{}\"", &[name]),
        Source::Folder(name) => tf("folder \"{}\"", &[name]),
    }
}

pub fn schema_snippet(body: &str) -> String {
    match serde_json::from_str(body) {
        Ok(v) => {
            let schema = serde_json::to_string_pretty(&crate::script::schema_of(&v))
                .unwrap_or_default()
                .replace('\n', "\n    ");
            format!(
                "pm.test(\"Response matches its schema\", function () {{\n    pm.response.to.have.jsonSchema({schema});\n}});\n"
            )
        }
        Err(e) => format!("// The response body isn't JSON: {e}\n"),
    }
}

/// The methods of a `.proto`, re-read when the path changes.
pub type Rpcs = Option<(String, Result<Vec<crate::grpc::Rpc>, String>)>;

pub fn rpc_of<'a>(req: &Request, rpcs: &'a Rpcs) -> Option<&'a crate::grpc::Rpc> {
    let reflected =
        |source: &str| req.proto.trim().is_empty() && source.starts_with(crate::grpc::REFLECTION);
    match rpcs {
        Some((source, Ok(list)))
            if req.method == "GRPC" && (*source == req.proto || reflected(source)) =>
        {
            list.iter().find(|r| r.name == req.rpc)
        }
        _ => None,
    }
}

/// Kinds whose messages are typed in the composer: WebSocket, Socket.IO, MQTT and a gRPC
/// client stream.
pub fn composes(req: &Request, rpcs: &Rpcs) -> bool {
    matches!(req.method.as_str(), "WS" | "SOCKETIO" | "MQTT" | "NATS")
        || rpc_of(req, rpcs).is_some_and(|r| r.client_streaming)
}

/// WebSocket, SSE and streaming gRPC methods connect instead of sending.
pub fn streams(req: &Request, rpcs: &Rpcs) -> bool {
    model::is_streaming(&req.method)
        || rpc_of(req, rpcs).is_some_and(|r| r.client_streaming || r.server_streaming)
        || stream::subscribes(req)
}

/// What typing into the URL field does beyond the text. A pasted curl command (devtools
/// "Copy as cURL") is imported, as in Postman; otherwise the query table follows the URL.
/// Gives the status line for an import: `Ok` to show, `Err` a failure.
pub fn url_edited(draft: &mut Request) -> Option<Result<String, String>> {
    let said = match draft.url.trim_start().starts_with("curl ") {
        true => Some(match crate::curl::from_curl(&draft.url) {
            Ok(r) => {
                (draft.method, draft.url, draft.params) = (r.method, r.url, r.params);
                (draft.headers, draft.body, draft.auth) = (r.headers, r.body, r.auth);
                draft.settings = r.settings;
                Ok(match crate::uploads::named(draft) {
                    0 => t("Imported curl command").to_owned(),
                    files => tf(
                        "Imported curl command; paths to files on this computer: {}",
                        &[&files],
                    ),
                })
            }
            Err(e) => Err(tf("curl import: {}", &[&e])),
        }),
        false => {
            draft.params_from_url();
            None
        }
    };
    draft.path_vars_from_url();
    said
}

/// GRAPHQL is a POST whose body is always a query, and the one way to send one: a switch
/// either way carries the query over, as the JSON that goes out. True when the request
/// just became a GraphQL one, whose query is what to show.
pub fn fit_body(draft: &mut Request) -> bool {
    let gql = draft.method == "GRAPHQL";
    if gql == matches!(draft.body, model::Body::GraphQL { .. }) {
        return false;
    }
    let body = std::mem::take(&mut draft.body);
    // Not to a stream or gRPC: the query's JSON went out as a handshake body, an auth
    // payload or a request message nobody wrote.
    let http = !model::is_streaming(&draft.method) && draft.method != "GRPC";
    draft.body = match gql || http {
        true => body.graphql_switched(gql),
        false => model::Body::None,
    };
    gql
}

pub const BULK_HINT: &str = n_("key: value, one per line; // in front turns a line off");

pub const VARS_HINT: &str = n_(
    "Each row sets a variable from the response, before the scripts and Asserts run, so \
    they can use it. Key: the variable, e.g. token. Value: what to take, as in Asserts: \
    res.body.access_token, res.body.items[0].id, res.headers['x-request-id'], res.status. \
    It goes to the selected environment (the globals when there is none), as \
    pm.environment.set does. A row that fails or finds nothing shows up under Tests.",
);

pub const ASSERTS_HINT: &str = n_(
    "Key: what to check, e.g. res.status, res.body.items.length, \
    res.body[0].id, res.headers['content-type'], res.responseTime.\n\
    Value: an operator and what to compare with, e.g. eq 200, neq, gt 0, gte, lt 500, lte, \
    in 200,201, notIn, contains ok, notContains, length 3, matches ^ok, notMatches, \
    startsWith, endsWith, between 1,10, isEmpty, isNotEmpty, isNull, isUndefined, isDefined, \
    isTruthy, isFalsy, isJson, isNumber, isString, isBoolean, isArray; no operator is eq. \
    {{variables}} work. Each row shows up under Tests.",
);

/// The header names a request's Headers table completes, with what each is for.
pub const HEADER_NAMES: &[(&str, &str)] = &[
    ("Accept", n_("media types the client takes")),
    ("Accept-Encoding", "gzip, deflate, br"),
    ("Accept-Language", "en-US, zh-TW"),
    ("Authorization", n_("credentials (or use the Auth tab)")),
    ("Cache-Control", "no-cache, max-age=0"),
    ("Connection", "keep-alive, close"),
    ("Content-Disposition", "attachment; filename=…"),
    ("Content-Encoding", "gzip"),
    ("Content-Type", n_("media type of the body")),
    ("Cookie", "name=value; …"),
    ("If-Match", n_("ETag to match")),
    ("If-Modified-Since", n_("HTTP date")),
    ("If-None-Match", n_("ETag from an earlier response")),
    ("Origin", n_("for CORS")),
    ("Pragma", "no-cache"),
    ("Range", "bytes=0-1023"),
    ("Referer", n_("the page linking here")),
    ("User-Agent", n_("client name and version")),
    ("X-API-Key", n_("API key (or use the Auth tab)")),
    ("X-Correlation-ID", n_("id to trace a call across services")),
    ("X-Forwarded-For", n_("client IP behind a proxy")),
    ("X-Request-ID", n_("id for this request")),
    ("X-Requested-With", "XMLHttpRequest"),
];

/// The values a Content-Type header's value completes.
pub const CONTENT_TYPES: &[(&str, &str)] = &[
    ("application/json", ""),
    ("application/xml", ""),
    ("application/x-www-form-urlencoded", ""),
    (
        "multipart/form-data",
        n_("set by the Body tab's form-data mode"),
    ),
    ("text/plain", ""),
    ("text/html", ""),
    ("text/csv", ""),
    ("application/octet-stream", n_("raw bytes")),
];

/// The rows from above that go out with a request, after its own: params, then headers.
/// A row of its own with the same name keeps one out.
pub type InheritedRows = (Vec<(Source, KeyValue)>, Vec<(Source, KeyValue)>);

pub fn inherited_rows(d: &Request) -> InheritedRows {
    let mut adopted = d.clone();
    adopted.adopt_inherited();
    let came = |own: usize, all: &[KeyValue], from: &[(Source, KeyValue)]| {
        let came = &all[own.min(all.len())..];
        (from.iter())
            .filter(|(_, r)| came.iter().any(|c| c.key == r.key))
            .cloned()
            .collect()
    };
    (
        came(d.params.len(), &adopted.params, &d.inherited.params),
        came(d.headers.len(), &adopted.headers, &d.inherited.headers),
    )
}

/// What Send adds to the headers of `d` that its Headers tab doesn't already list, as
/// (name, value, where from). None for gRPC, which goes out its own way.
pub fn added_on_send(
    d: &Request,
    vars: &HashMap<String, String>,
    net: &crate::net::Network,
) -> Vec<(String, String, &'static str)> {
    if d.method == "GRPC" {
        return Vec::new();
    }
    let (_, inherited) = inherited_rows(d);
    let (wire, _) = d.resolved(vars);
    let mut auto = crate::http::auto_headers(wire, &d.headers, net);
    auto.retain(|(k, _, _)| !(inherited.iter()).any(|(_, c)| c.key.trim().eq_ignore_ascii_case(k)));
    auto
}

/// A folder's or an environment's rows from above that its own don't replace (a row of the
/// same name does; header names in any case).
pub fn rows_above<'a>(
    rows: &'a [(Source, KeyValue)],
    own: &[KeyValue],
    headers: bool,
) -> Vec<&'a (Source, KeyValue)> {
    let same = |a: &str, b: &str| match headers {
        true => a.eq_ignore_ascii_case(b),
        false => a == b,
    };
    let mine = |key: &str| own.iter().any(|o| same(o.key.trim(), key.trim()));
    rows.iter().filter(|(_, r)| !mine(&r.key)).collect()
}
