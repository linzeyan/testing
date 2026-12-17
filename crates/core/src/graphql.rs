//! GraphQL schema introspection and operation generation for the schema explorer.

use std::collections::BTreeMap;

use serde_json::Value;

/// Only what the explorer shows: root fields, argument types, and every type's fields,
/// input fields and enum values.
pub const INTROSPECTION: &str = "query IntrospectionQuery {
  __schema {
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types {
      kind
      name
      fields(includeDeprecated: false) {
        name
        description
        args { name type { ...TypeRef } }
        type { ...TypeRef }
      }
      inputFields { name description type { ...TypeRef } }
      enumValues(includeDeprecated: false) { name description }
    }
  }
}
fragment TypeRef on __Type {
  kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } }
}";

/// Whether the document's (first) operation is a subscription: it then streams over a
/// WebSocket instead of a POST.
pub fn is_subscription(query: &str) -> bool {
    let code = query
        .lines()
        .map(|l| l.split('#').next().unwrap_or_default());
    let code: String = code.collect::<Vec<_>>().join(" ");
    code.trim_start()
        .strip_prefix("subscription")
        .is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
        })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub description: String,
    pub args: Vec<(String, String)>,
    /// As written in SDL, e.g. `[User!]!`; empty for an enum value.
    pub ty: String,
    /// The named type inside the wrappers, e.g. `User`.
    pub base: String,
}

#[derive(Clone, Debug)]
pub struct Type {
    /// `OBJECT`, `INTERFACE`, `INPUT_OBJECT` or `ENUM`.
    pub kind: String,
    /// Its fields, an input's fields, or an enum's values.
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub query: Vec<Field>,
    pub mutation: Vec<Field>,
    pub subscription: Vec<Field>,
    /// Every named type that has fields or values, by name.
    types: BTreeMap<String, Type>,
    /// The root types: their fields are `query`, `mutation` and `subscription`.
    roots: Vec<String>,
}

/// How many objects deep a clicked field's selection goes. A connection takes three
/// (`edges { node { … } }`); past that, a big schema's query runs to thousands of lines.
const SELECT_DEPTH: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Operation {
    Query,
    Mutation,
    Subscription,
}

/// Parses an introspection response body (`{"data": {"__schema": …}}`).
pub fn parse(body: &str) -> Result<Schema, String> {
    let json: Value =
        serde_json::from_str(body).map_err(|e| format!("response is not JSON: {e}"))?;
    let schema = &json["data"]["__schema"];
    if schema.is_null() {
        let errors = json["errors"].to_string();
        return Err(format!(
            "no schema in the response (is introspection disabled?) {errors}"
        ));
    }
    let mut types = BTreeMap::new();
    // Scalars and unions too, with no fields: a selection must know them from objects.
    for t in schema["types"].as_array().into_iter().flatten() {
        let Some(name) = t["name"].as_str().filter(|n| !n.starts_with("__")) else {
            continue;
        };
        let fields = (["fields", "inputFields", "enumValues"].iter())
            .find_map(|key| t[*key].as_array())
            .map_or_else(Vec::new, |f| f.iter().map(field).collect());
        let kind = t["kind"].as_str().unwrap_or_default().to_owned();
        types.insert(name.to_owned(), Type { kind, fields });
    }
    let roots: Vec<String> = (["queryType", "mutationType", "subscriptionType"].iter())
        .filter_map(|key| schema[*key]["name"].as_str().map(str::to_owned))
        .collect();
    let root = |key: &str| {
        let name = schema[key]["name"].as_str();
        (name.and_then(|n| types.get(n))).map_or_else(Vec::new, |t| t.fields.clone())
    };
    Ok(Schema {
        query: root("queryType"),
        mutation: root("mutationType"),
        subscription: root("subscriptionType"),
        types,
        roots,
    })
}

fn field(v: &Value) -> Field {
    // An enum value has no type.
    let (ty, base) = match v["type"].is_null() {
        true => Default::default(),
        false => type_ref(&v["type"]),
    };
    Field {
        name: v["name"].as_str().unwrap_or_default().to_owned(),
        description: v["description"].as_str().unwrap_or_default().to_owned(),
        args: v["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let name = a["name"].as_str().unwrap_or_default().to_owned();
                (name, type_ref(&a["type"]).0)
            })
            .collect(),
        ty,
        base,
    }
}

/// (SDL notation, named base type) of an introspection `__Type` reference.
fn type_ref(t: &Value) -> (String, String) {
    match t["kind"].as_str() {
        Some("NON_NULL") => {
            let (inner, base) = type_ref(&t["ofType"]);
            (format!("{inner}!"), base)
        }
        Some("LIST") => {
            let (inner, base) = type_ref(&t["ofType"]);
            (format!("[{inner}]"), base)
        }
        _ => {
            let name = t["name"].as_str().unwrap_or("?").to_owned();
            (name.clone(), name)
        }
    }
}

impl Schema {
    /// The fields (or values) of the named type, if it has any.
    pub fn fields_of(&self, name: &str) -> Option<&[Field]> {
        (self.types.get(name))
            .map(|t| &t.fields[..])
            .filter(|f| !f.is_empty())
    }

    /// The types to browse, by name: all with fields or values but the query and mutation
    /// types.
    pub fn listed(&self) -> impl Iterator<Item = (&str, &Type)> {
        let roots = &self.roots;
        (self.types.iter())
            .filter(move |(name, t)| !roots.contains(name) && !t.fields.is_empty())
            .map(|(name, t)| (name.as_str(), t))
    }

    /// Whether a selection goes inside a field of this type.
    fn composite(&self, name: &str) -> bool {
        (self.types.get(name))
            .is_some_and(|t| matches!(t.kind.as_str(), "OBJECT" | "INTERFACE" | "UNION"))
    }

    /// Whether a field of this type is selected bare. One the schema doesn't list counts
    /// as a scalar.
    fn leaf(&self, name: &str) -> bool {
        (self.types.get(name)).is_none_or(|t| matches!(t.kind.as_str(), "SCALAR" | "ENUM"))
    }

    /// The selection inside a field of type `base`, a line each, `indent` levels in: its
    /// leaves, and its object fields with theirs, `SELECT_DEPTH` objects down. Left out:
    /// a type already on the way in (`User.friends` would go round forever), a field with
    /// a required argument (it can't go in bare) and a union's (it needs fragments).
    fn selection(&self, base: &str, indent: usize, path: &mut Vec<String>) -> Vec<String> {
        let Some(t) = self.types.get(base).filter(|_| self.composite(base)) else {
            return Vec::new();
        };
        path.push(base.to_owned());
        let pad = "  ".repeat(indent);
        let mut lines = Vec::new();
        for f in &t.fields {
            if f.args.iter().any(|(_, ty)| ty.ends_with('!')) {
                continue;
            }
            if self.leaf(&f.base) {
                lines.push(format!("{pad}{}", f.name));
            } else if path.len() < SELECT_DEPTH && !path.contains(&f.base) {
                let inner = self.selection(&f.base, indent + 1, path);
                if !inner.is_empty() {
                    lines.push(format!("{pad}{} {{", f.name));
                    lines.extend(inner);
                    lines.push(format!("{pad}}}"));
                }
            }
        }
        path.pop();
        lines
    }

    /// For the word ending at byte `at` of a query: where it starts and the fields that can
    /// go there, those starting with it first, each with its arguments and type. None
    /// outside a selection set, in arguments, strings and comments, for names that aren't
    /// fields (fragments, types, directives, variables), or once a field's whole name is
    /// typed: Enter then ends the line instead of picking a longer one.
    pub fn complete(&self, text: &str, at: usize) -> Option<(usize, Vec<(String, String)>)> {
        let word = |c: char| c == '_' || c.is_ascii_alphanumeric();
        let start = text[..at].trim_end_matches(word).len();
        let typed = &text[start..at];
        if typed.is_empty() || typed.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let fields = self.fields_at(&text[..start])?;
        if fields.iter().any(|f| f.name == typed) {
            return None;
        }
        let typed = typed.to_lowercase();
        let mut hits: Vec<&Field> = (fields.iter())
            .filter(|f| f.name.to_lowercase().contains(&typed))
            .collect();
        hits.sort_by_key(|f| !f.name.to_lowercase().starts_with(&typed));
        let signature = |f: &Field| match f.args.is_empty() {
            true => f.ty.clone(),
            false => {
                let args: Vec<_> = f.args.iter().map(|(n, t)| format!("{n}: {t}")).collect();
                format!("({}) {}", args.join(", "), f.ty)
            }
        };
        let list: Vec<_> = hits
            .iter()
            .map(|f| (f.name.clone(), signature(f)))
            .collect();
        (!list.is_empty()).then_some((start, list))
    }

    /// The fields that can be selected where `before` ends, if that's where a field's
    /// name goes.
    fn fields_at(&self, before: &str) -> Option<&[Field]> {
        // The tokens skip comments and strings whole, so the cursor being in one is seen
        // on its line.
        let line = &before[before.rfind('\n').map_or(0, |n| n + 1)..];
        let mut quoted = false;
        for c in line.chars() {
            match c {
                '"' => quoted = !quoted,
                '#' if !quoted => return None,
                _ => {}
            }
        }
        if quoted {
            return None;
        }
        let p = Parser::new(before);
        let token = |i: usize| p.tokens.get(i).map_or("", |&(s, e)| &before[s..e]);
        let of = |name: &str| self.types.get(name).map_or(&[][..], |t| &t.fields[..]);
        // Each open selection set's fields; what the next `{` opens.
        let (mut sets, mut next): (Vec<&[Field]>, Option<&[Field]>) = (Vec::new(), None);
        let (mut parens, mut i) = (0usize, 0);
        while i < p.tokens.len() {
            let t = token(i);
            i += 1;
            match t {
                "(" => parens += 1,
                ")" => parens = parens.saturating_sub(1),
                _ if parens > 0 => {}
                "{" => sets.push(next.take().unwrap_or(match sets.is_empty() {
                    // The `{ … }` shorthand is a query.
                    true => &self.query,
                    false => &[],
                })),
                "}" => {
                    sets.pop();
                }
                "query" if sets.is_empty() => next = Some(&self.query),
                "mutation" if sets.is_empty() => next = Some(&self.mutation),
                // Not introspected: its fields are unknown.
                "subscription" if sets.is_empty() => next = Some(&[]),
                // `fragment F on Type`, `... on Type`.
                "on" if sets.is_empty() || token(i - 2) == "..." => {
                    next = Some(of(token(i)));
                    i += 1;
                }
                // A fragment spread's name, a directive's.
                "..." | "@" if token(i) != "on" => i += 1,
                // In `alias: field` the field's name comes next and replaces the alias's
                // guess.
                name if !sets.is_empty() && Parser::name(name) => {
                    let set = sets.last().copied().unwrap_or_default();
                    let f = set.iter().find(|f| f.name == name);
                    next = Some(f.map_or(&[], |f| of(&f.base)));
                }
                _ => {}
            }
        }
        let last = token(p.tokens.len().wrapping_sub(1));
        let named = matches!(last, "..." | "@" | "$" | "on");
        (parens == 0 && !named)
            .then(|| sets.last().copied())
            .flatten()
    }

    /// The fields `path` names, from a root field of `op` down.
    fn resolve(&self, op: Operation, path: &[String]) -> Option<Vec<&Field>> {
        let mut fields = match op {
            Operation::Query => &self.query[..],
            Operation::Mutation => &self.mutation[..],
            Operation::Subscription => &self.subscription[..],
        };
        let mut out = Vec::new();
        for name in path {
            let f = fields.iter().find(|f| &f.name == name)?;
            out.push(f);
            fields = self.types.get(&f.base).map_or(&[][..], |t| &t.fields);
        }
        (!out.is_empty()).then_some(out)
    }

    /// `path[0]` with the rest of the path inside it, a line each, `indent` levels in.
    /// The last field selects every field of its result (see `selection`). `calls[i]`
    /// is `path[i]`'s argument list.
    fn path_lines(&self, path: &[&Field], calls: &[String], indent: usize) -> Vec<String> {
        let pad = "  ".repeat(indent);
        let (f, call) = (path[0], &calls[0]);
        let inner = match path.len() {
            1 if !self.composite(&f.base) => return vec![format!("{pad}{}{call}", f.name)],
            1 => {
                let mut lines = self.selection(&f.base, indent + 1, &mut Vec::new());
                // A union, or an object with nothing to select bare, still needs one.
                if lines.is_empty() {
                    lines.push(format!("{pad}  __typename"));
                }
                lines
            }
            _ => self.path_lines(&path[1..], &calls[1..], indent + 1),
        };
        let mut lines = vec![format!("{pad}{}{call} {{", f.name)];
        lines.extend(inner);
        lines.push(format!("{pad}}}"));
        lines
    }

    /// An operation down `path` (field names from a root field of `op`), every argument
    /// on the way a variable, the last field selecting every field of its result.
    /// Returns (query text, variables JSON).
    pub fn operation(&self, op: Operation, path: &[String]) -> Option<(String, String)> {
        let fields = self.resolve(op, path)?;
        let mut decls = Vec::new();
        let calls: Vec<_> = (fields.iter()).map(|f| call(f, &[], &mut decls)).collect();
        let mut name: Vec<char> = fields[0].name.chars().collect();
        if let Some(c) = name.first_mut() {
            *c = c.to_ascii_uppercase();
        }
        let name: String = name.into_iter().collect();
        let head = match decls.is_empty() {
            true => String::new(),
            false => format!("({})", declare(&decls)),
        };
        let lines = self.path_lines(&fields, &calls, 1);
        let text = format!(
            "{} {name}{head} {{\n{}\n}}\n",
            op.keyword(),
            lines.join("\n")
        );
        Some((text, with_variables("", &decls)))
    }

    /// `query` with `path` (as in `operation`) added to its first operation: what of the
    /// path isn't there yet goes inside the part that is, new arguments declared as
    /// variables (`variables` gets them too). The rest of the text is left as written.
    /// A query that has no such operation, or doesn't parse, becomes `operation`'s.
    pub fn add(
        &self,
        op: Operation,
        path: &[String],
        query: &str,
        variables: &str,
    ) -> Option<(String, String)> {
        let fields = self.resolve(op, path)?;
        let doc = Parser::new(query).operation();
        let Some(doc) = doc.filter(|d| {
            d.keyword == op.keyword() || (d.keyword.is_empty() && op == Operation::Query)
        }) else {
            return self.operation(op, path);
        };
        let (mut sel, mut k, mut bare) = (&doc.sel, 0, None);
        while let Some(f) = fields.get(k) {
            let Some(found) = sel.fields.iter().find(|x| x.name == f.name) else {
                break;
            };
            k += 1;
            match &found.sel {
                Some(s) => sel = s,
                // Selected bare, though more of the path goes inside it.
                None => {
                    bare = Some(found.end);
                    break;
                }
            }
        }
        if k == fields.len() {
            return Some((query.to_owned(), variables.to_owned()));
        }
        let mut decls = Vec::new();
        let calls: Vec<_> = (fields[k..].iter())
            .map(|f| call(f, &doc.declared, &mut decls))
            .collect();
        let lines = self.path_lines(&fields[k..], &calls, 0);
        let inline = lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
        let close = sel.close;
        let line_start = query[..close].rfind('\n').map_or(0, |n| n + 1);
        let body = match bare {
            Some(end) => (end, format!(" {{ {inline} }}")),
            // The `}` on a line of its own: the new lines go above it, a level further in.
            None if query[line_start..close].trim().is_empty() => {
                let pad = format!("{}  ", &query[line_start..close]);
                let text = lines.iter().map(|l| format!("{pad}{l}\n")).collect();
                (line_start, text)
            }
            None => {
                let lead = match query[..close].ends_with(char::is_whitespace) {
                    true => "",
                    false => " ",
                };
                (close, format!("{lead}{inline} "))
            }
        };
        let mut text = query.to_owned();
        text.insert_str(body.0, &body.1);
        // Before the body, so its offset still holds.
        if !decls.is_empty() {
            let list = declare(&decls);
            let (at, head) = match (doc.keyword.is_empty(), doc.vars) {
                // `{ … }` can't declare variables; `query (…) { … }` can.
                (true, _) => (doc.open, format!("query ({list}) ")),
                (false, Some(close)) => match doc.declared.is_empty() {
                    true => (close, list),
                    false => (close, format!(", {list}")),
                },
                (false, None) => (doc.head, format!("({list})")),
            };
            text.insert_str(at, &head);
        }
        Some((text, with_variables(variables, &decls)))
    }
}

impl Operation {
    fn keyword(self) -> &'static str {
        match self {
            Operation::Query => "query",
            Operation::Mutation => "mutation",
            Operation::Subscription => "subscription",
        }
    }
}

/// `f`'s arguments as a call, `(id: $id)`, each a variable added to `decls` (name, type);
/// one taken already (in `declared` or `decls`) gets a number, `$id2`.
fn call(f: &Field, declared: &[String], decls: &mut Vec<(String, String)>) -> String {
    if f.args.is_empty() {
        return String::new();
    }
    let mut args = Vec::new();
    for (arg, ty) in &f.args {
        let taken = |n: &str| {
            declared
                .iter()
                .chain(decls.iter().map(|d| &d.0))
                .any(|d| d == n)
        };
        let mut name = arg.clone();
        let mut n = 1;
        while taken(&name) {
            n += 1;
            name = format!("{arg}{n}");
        }
        args.push(format!("{arg}: ${name}"));
        decls.push((name, ty.clone()));
    }
    format!("({})", args.join(", "))
}

fn declare(decls: &[(String, String)]) -> String {
    let list: Vec<_> = decls.iter().map(|(n, t)| format!("${n}: {t}")).collect();
    list.join(", ")
}

/// `variables` (a JSON object) with a null for each new variable. Text that isn't a JSON
/// object is the user's to fix; it's left alone.
fn with_variables(variables: &str, decls: &[(String, String)]) -> String {
    if decls.is_empty() {
        return variables.to_owned();
    }
    let mut map = match variables.trim() {
        "" => serde_json::Map::new(),
        v => match serde_json::from_str(v) {
            Ok(map) => map,
            Err(_) => return variables.to_owned(),
        },
    };
    for (name, _) in decls {
        map.entry(name.as_str()).or_insert(Value::Null);
    }
    serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default()
}

/// A variable an operation declares: `$name: Type = default`.
#[derive(Debug, PartialEq)]
pub struct Declared {
    pub name: String,
    /// As written, without spaces: `[ID!]!`.
    pub ty: String,
    /// The default value's text, if it has one.
    pub default: Option<String>,
}

impl Declared {
    /// The server refuses the operation without a value for it.
    pub fn required(&self) -> bool {
        self.ty.ends_with('!') && self.default.is_none()
    }
}

/// The variables the document's first operation declares, in order.
pub fn declared(query: &str) -> Vec<Declared> {
    let p = Parser::new(query);
    let token = |i: usize| p.tokens.get(i).map_or("", |&(s, e)| &query[s..e]);
    // Fragments may come first; a field named `query` is inside braces.
    let (mut i, mut depth) = (0, 0);
    loop {
        match token(i) {
            "" => return Vec::new(),
            "{" => depth += 1,
            "}" => depth -= 1,
            "query" | "mutation" | "subscription" if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    i += 1;
    if Parser::name(token(i)) {
        i += 1;
    }
    if token(i) != "(" {
        return Vec::new();
    }
    i += 1;
    let mut out = Vec::new();
    while token(i) == "$" && token(i + 2) == ":" {
        let name = token(i + 1).to_owned();
        i += 3;
        let mut ty = String::new();
        while !matches!(token(i), "=" | "$" | "@" | ")" | "") {
            ty.push_str(token(i));
            i += 1;
        }
        let mut default = None;
        if token(i) == "=" {
            i += 1;
            let (from, mut nest) = (p.at(i), 0);
            while !token(i).is_empty() && (nest > 0 || !matches!(token(i), "$" | "@" | ")")) {
                match token(i) {
                    "{" | "[" | "(" => nest += 1,
                    "}" | "]" | ")" => nest -= 1,
                    _ => {}
                }
                i += 1;
            }
            // Commas are whitespace, so the one before the next variable is in the slice.
            let text = query[from..p.at(i)].trim().trim_end_matches(',').trim_end();
            default = Some(text.to_owned());
        }
        while token(i) == "@" {
            i += 2;
            if token(i) == "(" {
                while !matches!(token(i), ")" | "") {
                    i += 1;
                }
                i += 1;
            }
        }
        out.push(Declared { name, ty, default });
    }
    out
}

/// How the variables form takes a value of a declared type.
#[derive(Debug, PartialEq)]
pub enum Input {
    /// String, ID: what's typed is the string.
    Text,
    /// Int, Float: the number as typed, so `{{count}}` goes in unquoted and arrives a number.
    Number {
        whole: bool,
    },
    Boolean,
    /// An enum's values; known once the schema is.
    Choice(Vec<String>),
    /// Lists and input objects: JSON as typed.
    Json,
    /// A type nothing tells about (a custom scalar, or no schema yet): JSON when it reads
    /// as JSON other than a string, else a string.
    Loose,
}

impl Input {
    pub fn of(ty: &str, schema: Option<&Schema>) -> Input {
        if ty.starts_with('[') {
            return Input::Json;
        }
        let base = ty.trim_end_matches('!');
        match base {
            "String" | "ID" => Input::Text,
            "Int" => Input::Number { whole: true },
            "Float" => Input::Number { whole: false },
            "Boolean" => Input::Boolean,
            _ => match schema.and_then(|s| s.types.get(base)) {
                Some(t) if t.kind == "ENUM" => {
                    Input::Choice(t.fields.iter().map(|f| f.name.clone()).collect())
                }
                Some(t) if t.kind == "INPUT_OBJECT" => Input::Json,
                _ => Input::Loose,
            },
        }
    }

    /// What the form shows for a value's JSON text: a string without its quotes, nothing
    /// for null.
    pub fn shown(&self, raw: &str) -> String {
        if raw == "null" {
            return String::new();
        }
        let string = || serde_json::from_str::<String>(raw).ok();
        match self {
            Input::Text | Input::Loose | Input::Choice(_) => string().unwrap_or(raw.to_owned()),
            Input::Number { .. } | Input::Json | Input::Boolean => raw.to_owned(),
        }
    }

    /// The JSON text for what was typed or picked; None leaves the variable out.
    pub fn stored(&self, typed: &str) -> Option<String> {
        if typed.trim().is_empty() {
            return None;
        }
        let quoted = || Value::from(typed).to_string();
        Some(match self {
            Input::Text | Input::Choice(_) => quoted(),
            Input::Number { .. } | Input::Json | Input::Boolean => typed.trim().to_owned(),
            Input::Loose => match serde_json::from_str::<Value>(typed) {
                Ok(v) if !v.is_string() => typed.trim().to_owned(),
                _ => quoted(),
            },
        })
    }

    /// Whether a value's JSON text can be sent as this type, `{{variables}}` aside.
    pub fn valid(&self, raw: &str) -> bool {
        let value = serde_json::from_str::<Value>(&without_variables(raw));
        match self {
            Input::Number { whole: true } => {
                value.is_ok_and(|v| v.is_null() || v.is_i64() || v.is_u64())
            }
            Input::Number { whole: false } => value.is_ok_and(|v| v.is_null() || v.is_number()),
            Input::Json => value.is_ok(),
            _ => true,
        }
    }
}

/// `text` with every `{{variable}}` a `0`, which is JSON in a string and out of one, to
/// check JSON that is only filled in when sent.
pub fn without_variables(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open..].find("}}") else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push('0');
        rest = &rest[open + close + 2..];
    }
    out.push_str(rest);
    out
}

/// A JSON object's members as (name, value text), read loosely: a value may be a
/// `{{variable}}` or half typed (a value left open takes the rest). None when the text
/// isn't an object. No text is no members.
pub fn members(text: &str) -> Option<Vec<(String, String)>> {
    let body = text.trim();
    if body.is_empty() {
        return Some(Vec::new());
    }
    let body = body.strip_prefix('{')?.strip_suffix('}')?;
    let b = body.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i == b.len() {
            return Some(out);
        }
        if b[i] != b'"' {
            return None;
        }
        let end = string_end(b, i);
        let name = serde_json::from_str(&body[i..end]).ok()?;
        i = end;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) != Some(&b':') {
            return None;
        }
        let (start, mut depth) = (i + 1, 0);
        i = start;
        while i < b.len() {
            match b[i] {
                b'"' => {
                    i = string_end(b, i);
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                b',' if depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        out.push((name, body[start..i].trim().to_owned()));
    }
}

/// Past the JSON string that starts at `i`, or the end if it isn't closed.
fn string_end(b: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// `members` as an object's text, one a line, the values as they are; none is no text.
pub fn object(members: &[(String, String)]) -> String {
    object_at(members, 0)
}

/// `object` for one `depth` objects in, indented to sit there; none is `{}` but at the top.
fn object_at(members: &[(String, String)], depth: usize) -> String {
    if members.is_empty() {
        return if depth == 0 {
            String::new()
        } else {
            "{}".into()
        };
    }
    let pad = "  ".repeat(depth);
    let lines: Vec<_> = (members.iter())
        .map(|(name, value)| format!("{pad}  {}: {value}", Value::from(name.as_str())))
        .collect();
    format!("{{\n{}\n{pad}}}", lines.join(",\n"))
}

/// `text` (an object, read as loosely as `members` reads it) with the member down `path`
/// set to `value`, or taken out for None; the objects on the way are made as needed. The
/// rest stays as written. None when something on the way isn't an object.
pub fn set_member(text: &str, path: &[String], value: Option<String>) -> Option<String> {
    set_at(text, path, value, 0)
}

fn set_at(text: &str, path: &[String], value: Option<String>, depth: usize) -> Option<String> {
    let text = if text.trim() == "null" { "" } else { text };
    let mut members = members(text)?;
    let (name, rest) = path.split_first()?;
    let at = members.iter().position(|m| m.0 == *name);
    let value = match rest.is_empty() {
        true => value,
        false => {
            let inner = at.map_or("", |i| members[i].1.as_str());
            Some(set_at(inner, rest, value, depth + 1)?)
        }
    };
    match (at, value) {
        (Some(i), Some(v)) => members[i].1 = v,
        (Some(i), None) => {
            members.remove(i);
        }
        (None, Some(v)) => members.push((name.clone(), v)),
        (None, None) => {}
    }
    Some(object_at(&members, depth))
}

impl Schema {
    /// A value of type `ty` for a variable or field called `name`: random of its type when
    /// `random`, as gRPC's Fill body is (a string as its name suggests: an email, a city…),
    /// else empty. An input object comes with its scalar and enum fields and the input
    /// fields it requires. Optional inputs are left out, for the form to tick: filter
    /// inputs (`where: { AND: [...] }`) hold themselves and would fill a page.
    pub fn sample(&self, name: &str, ty: &str, random: bool) -> Value {
        self.sample_in(name, ty, random, 0)
    }

    fn sample_in(&self, name: &str, ty: &str, random: bool, depth: usize) -> Value {
        use crate::fake::below;
        let ty = ty.trim_end_matches('!');
        if let Some(inner) = ty.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            return Value::Array(vec![self.sample_in(name, inner, random, depth)]);
        }
        match (ty, random) {
            ("Int", true) => below(1000).into(),
            ("Float", true) => (below(100_000) as f64 / 100.0).into(),
            ("Boolean", true) => (below(2) == 1).into(),
            ("String", true) => crate::grpc::text_for(name).into(),
            ("ID", true) => crate::fake::value("$randomUUID").into(),
            ("Int", false) => 0.into(),
            ("Float", false) => 0.0.into(),
            ("Boolean", false) => false.into(),
            ("String" | "ID", false) => "".into(),
            _ => match self.types.get(ty) {
                Some(t) if t.kind == "ENUM" && !t.fields.is_empty() => {
                    let i = if random {
                        below(t.fields.len() as u64)
                    } else {
                        0
                    };
                    t.fields[i as usize].name.clone().into()
                }
                Some(t) if t.kind == "INPUT_OBJECT" && depth < SELECT_DEPTH => {
                    let fields = (t.fields.iter())
                        .filter(|f| f.ty.ends_with('!') || !self.is_input(&f.ty))
                        .map(|f| {
                            let value = self.sample_in(&f.name, &f.ty, random, depth + 1);
                            (f.name.clone(), value)
                        })
                        .collect();
                    Value::Object(fields)
                }
                _ => Value::Null,
            },
        }
    }

    /// `variables` with a random value for each variable `query` declares that is null, as
    /// clicking a field in the explorer adds them; values already there are kept.
    pub fn fill_nulls(&self, query: &str, variables: &str) -> String {
        let Some(mut members) = members(variables) else {
            return variables.to_owned();
        };
        for d in declared(query) {
            if let Some(m) = members
                .iter_mut()
                .find(|(n, v)| *n == d.name && v == "null")
            {
                m.1 = self.sample(&d.name, &d.ty, true).to_string();
            }
        }
        object(&members)
    }

    /// Whether `ty`'s named type is an input object.
    pub fn is_input(&self, ty: &str) -> bool {
        let base = ty.trim_matches(|c| matches!(c, '[' | ']' | '!'));
        self.types
            .get(base)
            .is_some_and(|t| t.kind == "INPUT_OBJECT")
    }
}

/// A selection set in a query's text: where its `}` is, and its fields.
struct Selection {
    close: usize,
    fields: Vec<Selected>,
}

struct Selected {
    /// The field's name, not its alias.
    name: String,
    /// Where it ends before its selection set: past arguments and directives.
    end: usize,
    sel: Option<Selection>,
}

/// A document's operation, with the places `add` writes to.
struct OperationText {
    /// `query`, `mutation`, `subscription`, or empty for the `{ … }` shorthand.
    keyword: String,
    /// Past the keyword and name: where a variable list would go.
    head: usize,
    /// The `)` closing its variable list, if it has one.
    vars: Option<usize>,
    declared: Vec<String>,
    /// Its `{`.
    open: usize,
    sel: Selection,
}

/// The query one field per line, two spaces a level, commas between arguments. None when
/// it has `#` comments, which the tokens leave out, or when the layout would change a
/// token: only whitespace and commas, both insignificant in GraphQL, may differ.
pub fn pretty(query: &str) -> Option<String> {
    let tokens = |text: &str| -> (Vec<String>, bool) {
        let p = Parser::new(text);
        let mut last = 0;
        let mut comment = false;
        for &(s, e) in &p.tokens {
            comment |= text[last..s].contains('#');
            last = e;
        }
        comment |= text[last..].contains('#');
        let list = p.tokens.iter().map(|&(s, e)| text[s..e].to_owned());
        (list.collect(), comment)
    };
    let (list, comment) = tokens(query);
    if comment {
        return None;
    }
    let mut out = String::new();
    // `depth`: selection sets; `nest`: brackets in arguments, objects there included.
    let (mut depth, mut nest, mut prev) = (0usize, 0usize, "");
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    for t in &list {
        let t = t.as_str();
        match t {
            "{" if nest == 0 => {
                out.push_str(if out.is_empty() { "{" } else { " {" });
                depth += 1;
                line(&mut out, depth);
            }
            "}" if nest == 0 => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth);
                out.push('}');
            }
            _ => {
                let item = t == "..." || Parser::name(t);
                if prev == "}" && nest == 0 && depth == 0 {
                    out.push_str("\n\n");
                } else if nest == 0
                    && depth > 0
                    && (prev == "}" || item)
                    && !matches!(prev, ":" | "@" | "..." | "on" | "{" | "$")
                {
                    line(&mut out, depth);
                } else if nest > 0
                    && !matches!(prev, "(" | "[" | "{" | ":" | "$" | "=" | "@")
                    && !matches!(t, ")" | "]" | "}" | ":" | "!" | "=" | "(")
                {
                    out.push_str(", ");
                } else if !out.is_empty()
                    && !matches!(prev, "(" | "[" | "{" | "$" | "@")
                    && !(prev == "..." && t != "on")
                    && !matches!(t, ")" | "]" | "}" | ":" | "!" | "(")
                {
                    out.push(' ');
                }
                out.push_str(t);
                match t {
                    "(" | "[" | "{" => nest += 1,
                    ")" | "]" | "}" => nest = nest.saturating_sub(1),
                    _ => {}
                }
            }
        }
        prev = t;
    }
    (tokens(&out).0 == list).then_some(out)
}

/// The names of the document's operations, in order.
pub fn operation_names(query: &str) -> Vec<String> {
    let p = Parser::new(query);
    let tokens: Vec<&str> = p.tokens.iter().map(|&(s, e)| &query[s..e]).collect();
    let (mut depth, mut names) = (0, Vec::new());
    for (i, t) in tokens.iter().enumerate() {
        match *t {
            "{" => depth += 1,
            "}" => depth -= 1,
            // Inside braces `query` is a field; outside, the keyword of an operation.
            "query" | "mutation" | "subscription" if depth == 0 => {
                if let Some(n) = tokens.get(i + 1).filter(|n| Parser::name(n)) {
                    names.push(n.to_string());
                }
            }
            _ => {}
        }
    }
    names
}

/// What goes out as `operationName`: nothing for a single operation, which the server runs
/// anyway; otherwise the picked one, or the first while none (or a renamed one) is picked,
/// since the server refuses to guess.
pub fn operation_name(query: &str, picked: &str) -> Option<String> {
    let names = operation_names(query);
    let name = names.iter().find(|n| *n == picked).or(names.first());
    name.filter(|_| names.len() > 1).cloned()
}

/// Just enough of a GraphQL parser to find where a path's fields are in a query: tokens
/// as byte ranges, strings and comments skipped whole so a brace in them is no brace.
struct Parser<'a> {
    src: &'a str,
    tokens: Vec<(usize, usize)>,
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let b = src.as_bytes();
        let mut tokens = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let start = i;
            match b[i] {
                // Commas are whitespace in GraphQL.
                b' ' | b'\t' | b'\r' | b'\n' | b',' => {
                    i += 1;
                    continue;
                }
                b'#' => {
                    while i < b.len() && b[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'"' if b[i..].starts_with(b"\"\"\"") => {
                    i += 3;
                    while i < b.len() && !b[i..].starts_with(b"\"\"\"") {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    i = (i + 3).min(b.len());
                }
                b'"' => {
                    i += 1;
                    while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                    i = (i + 1).min(b.len());
                }
                b'.' if b[i..].starts_with(b"...") => i += 3,
                c if c == b'_' || c.is_ascii_alphabetic() => {
                    while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
                        i += 1;
                    }
                }
                c if c == b'-' || c.is_ascii_digit() => {
                    while i < b.len() && (b"-+.".contains(&b[i]) || b[i].is_ascii_alphanumeric()) {
                        i += 1;
                    }
                }
                _ => i += src[i..].chars().next().map_or(1, char::len_utf8),
            }
            tokens.push((start, i));
        }
        Parser { src, tokens, i: 0 }
    }

    fn peek(&self) -> &'a str {
        let src = self.src;
        self.tokens.get(self.i).map_or("", |&(s, e)| &src[s..e])
    }

    fn next(&mut self) -> &'a str {
        let t = self.peek();
        self.i += 1;
        t
    }

    /// Where the token at `i` starts, or the text's end.
    fn at(&self, i: usize) -> usize {
        self.tokens.get(i).map_or(self.src.len(), |t| t.0)
    }

    fn name(t: &str) -> bool {
        t.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
    }

    /// Past a parenthesized list, if one is next.
    fn parens(&mut self) -> Option<()> {
        if self.peek() != "(" {
            return Some(());
        }
        let mut depth = 0;
        loop {
            match self.next() {
                "(" => depth += 1,
                ")" => depth -= 1,
                "" => return None,
                _ => {}
            }
            if depth == 0 {
                return Some(());
            }
        }
    }

    fn directives(&mut self) -> Option<()> {
        while self.peek() == "@" {
            self.i += 2;
            self.parens()?;
        }
        Some(())
    }

    fn selection(&mut self) -> Option<Selection> {
        if self.next() != "{" {
            return None;
        }
        let mut fields = Vec::new();
        loop {
            match self.next() {
                "}" => {
                    let close = self.at(self.i - 1);
                    return Some(Selection { close, fields });
                }
                // A fragment: not looked into, the path goes in beside it.
                "..." => {
                    match self.peek() {
                        "on" => self.i += 2,
                        t if Self::name(t) => self.i += 1,
                        _ => {}
                    }
                    self.directives()?;
                    if self.peek() == "{" {
                        self.selection()?;
                    }
                }
                t if Self::name(t) => {
                    let mut name = t;
                    if self.peek() == ":" {
                        self.i += 1;
                        name = self.next();
                    }
                    self.parens()?;
                    self.directives()?;
                    let end = self.tokens[self.i - 1].1;
                    let sel = match self.peek() {
                        "{" => Some(self.selection()?),
                        _ => None,
                    };
                    fields.push(Selected {
                        name: name.to_owned(),
                        end,
                        sel,
                    });
                }
                _ => return None,
            }
        }
    }

    /// The document's first operation, past any fragments before it.
    fn operation(mut self) -> Option<OperationText> {
        loop {
            match self.peek() {
                "fragment" => {
                    // fragment Name on Type
                    self.i += 4;
                    self.directives()?;
                    self.selection()?;
                }
                "{" => {
                    let open = self.at(self.i);
                    let sel = self.selection()?;
                    let keyword = String::new();
                    let (head, vars, declared) = (open, None, Vec::new());
                    return Some(OperationText {
                        keyword,
                        head,
                        vars,
                        declared,
                        open,
                        sel,
                    });
                }
                k @ ("query" | "mutation" | "subscription") => {
                    self.i += 1;
                    if Self::name(self.peek()) {
                        self.i += 1;
                    }
                    let head = self.tokens[self.i - 1].1;
                    let (mut vars, mut declared) = (None, Vec::new());
                    if self.peek() == "(" {
                        let from = self.i;
                        self.parens()?;
                        vars = Some(self.at(self.i - 1));
                        for i in from..self.i {
                            let (s, e) = self.tokens[i];
                            if &self.src[s..e] == "$" {
                                let (s, e) = self.tokens[i + 1];
                                declared.push(self.src[s..e].to_owned());
                            }
                        }
                    }
                    self.directives()?;
                    let open = self.at(self.i);
                    let sel = self.selection()?;
                    let keyword = k.to_owned();
                    return Some(OperationText {
                        keyword,
                        head,
                        vars,
                        declared,
                        open,
                        sel,
                    });
                }
                _ => return None,
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod tests {
    use super::*;

    fn named(kind: &str, name: &str) -> Value {
        serde_json::json!({ "kind": kind, "name": name })
    }

    fn wrap(kind: &str, inner: Value) -> Value {
        serde_json::json!({ "kind": kind, "name": null, "ofType": inner })
    }

    pub fn sample() -> String {
        let id = wrap("NON_NULL", named("SCALAR", "ID"));
        let users = wrap(
            "NON_NULL",
            wrap("LIST", wrap("NON_NULL", named("OBJECT", "User"))),
        );
        serde_json::json!({ "data": { "__schema": {
            "queryType": { "name": "Query" },
            "mutationType": null,
            "types": [
                { "kind": "OBJECT", "name": "Query", "fields": [
                    { "name": "users", "args": [
                        { "name": "first", "type": named("SCALAR", "Int") }
                    ], "type": users },
                    { "name": "user", "args": [ { "name": "id", "type": id } ],
                      "type": named("OBJECT", "User") },
                    { "name": "version", "args": [], "type": named("SCALAR", "String") }
                ]},
                { "kind": "OBJECT", "name": "User", "fields": [
                    { "name": "id", "args": [], "type": id },
                    { "name": "name", "args": [], "type": named("SCALAR", "String") },
                    { "name": "role", "args": [], "type": named("ENUM", "Role") },
                    { "name": "friends", "args": [], "type": users }
                ]},
                { "kind": "ENUM", "name": "Role", "fields": null, "enumValues": [
                    { "name": "ADMIN", "description": "Can do anything" },
                    { "name": "GUEST" }
                ]},
                { "kind": "INPUT_OBJECT", "name": "UserInput", "fields": null, "inputFields": [
                    { "name": "name", "type": wrap("NON_NULL", named("SCALAR", "String")) },
                    { "name": "email", "type": named("SCALAR", "String") },
                    { "name": "friend", "type": named("INPUT_OBJECT", "UserInput") }
                ]},
                { "kind": "SCALAR", "name": "String", "fields": null },
                { "kind": "OBJECT", "name": "__Type", "fields": [] }
            ]
        }}})
        .to_string()
    }

    #[test]
    fn declared_variables_come_with_their_types_and_defaults() {
        let query = "fragment F on User { id }\n\
            query Users($first: Int = 10, $role: Role!, $ids: [ID!]! = [\"a\", \"b\"] \
            $input: UserInput @deprecated) {\n  query: users(first: $first) { ...F }\n}";
        let d = declared(query);
        let got: Vec<_> = (d.iter())
            .map(|d| (d.name.as_str(), d.ty.as_str(), d.default.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("first", "Int", Some("10")),
                ("role", "Role!", None),
                ("ids", "[ID!]!", Some("[\"a\", \"b\"]")),
                ("input", "UserInput", None),
            ]
        );
        // A default satisfies a required type.
        assert!(!d[0].required() && d[1].required() && !d[2].required());
        assert!(declared("{ users { id } }").is_empty());
        assert!(declared("query { users { id } }").is_empty());
        assert!(declared("").is_empty());
    }

    #[test]
    fn the_variables_form_types_values_by_their_declaration() {
        let schema = parse(&sample()).unwrap();
        let of = |ty| Input::of(ty, Some(&schema));
        // A string is typed bare and kept quoted; nothing typed leaves the variable out.
        let text = of("ID!");
        assert_eq!(text, Input::Text);
        assert_eq!(text.stored("a\"b").as_deref(), Some(r#""a\"b""#));
        assert_eq!(text.shown(r#""a\"b""#), "a\"b");
        assert_eq!(text.stored("  "), None);
        assert_eq!(text.shown("null"), "");
        // A number goes in as typed, a variable unquoted, so it arrives a number.
        let int = of("Int");
        assert_eq!(int.stored("{{count}}").as_deref(), Some("{{count}}"));
        assert!(int.valid("{{count}}") && int.valid("12") && int.valid("null"));
        assert!(!int.valid("1.5") && !int.valid("abc"));
        assert!(of("Float").valid("1.5"));
        assert_eq!(of("Boolean"), Input::Boolean);
        // An enum picks from its values once the schema is known; before, a guess.
        assert_eq!(
            of("Role!"),
            Input::Choice(vec!["ADMIN".into(), "GUEST".into()])
        );
        assert_eq!(of("Role").stored("ADMIN").as_deref(), Some("\"ADMIN\""));
        assert_eq!(Input::of("Role", None), Input::Loose);
        // Lists and inputs are JSON, checked with their variables left out.
        assert_eq!(of("[ID!]"), Input::Json);
        assert_eq!(of("UserInput!"), Input::Json);
        assert!(of("UserInput").valid(r#"{"name": "{{user}}", "n": {{n}}}"#));
        assert!(!of("UserInput").valid(r#"{"name": "#));
        // A custom scalar: JSON if it reads as such, else a string.
        let loose = of("DateTime");
        assert_eq!(
            loose.stored("2026-10-12").as_deref(),
            Some("\"2026-10-12\"")
        );
        assert_eq!(loose.stored("{\"a\": 1}").as_deref(), Some("{\"a\": 1}"));
        assert_eq!(loose.stored("\"x\"").as_deref(), Some(r#""\"x\"""#));
    }

    #[test]
    fn variables_text_reads_loosely_and_goes_back_as_it_was() {
        let text = "{\n  \"id\": \"a,}\",\n  \"n\": {{count}},\n  \
            \"input\": {\n    \"tags\": [1, 2]\n  }\n}";
        let m = members(text).unwrap();
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            m,
            [
                pair("id", "\"a,}\""),
                pair("n", "{{count}}"),
                pair("input", "{\n    \"tags\": [1, 2]\n  }"),
            ]
        );
        assert_eq!(object(&m), text);
        // Half typed: a value left open takes the rest, and goes back as it was.
        let half = "{\n  \"input\": {\"name\": \"ad\n}";
        let m = members(half).unwrap();
        assert_eq!(m, [pair("input", "{\"name\": \"ad")]);
        assert_eq!(object(&m), half);
        assert_eq!(members(""), Some(vec![]));
        assert_eq!(members(" {} "), Some(vec![]));
        assert_eq!(object(&[]), "");
        assert_eq!(members("[1]"), None);
        assert_eq!(members("{ id: 1 }"), None);
    }

    #[test]
    fn an_input_fills_in_without_running_away() {
        let mut doc: Value = serde_json::from_str(&sample()).unwrap();
        let types = doc["data"]["__schema"]["types"].as_array_mut().unwrap();
        types.push(serde_json::json!({ "kind": "INPUT_OBJECT", "name": "Filter",
            "inputFields": [
                { "name": "role", "type": named("ENUM", "Role") },
                { "name": "and", "type": wrap("LIST", named("INPUT_OBJECT", "Filter")) },
                { "name": "not", "type": named("INPUT_OBJECT", "Filter") },
                { "name": "user", "type": wrap("NON_NULL", named("INPUT_OBJECT", "UserInput")) },
                { "name": "after", "type": named("SCALAR", "Int") }
            ]
        }));
        let schema = parse(&doc.to_string()).unwrap();
        // Optional inputs stay out; the required one comes with its fields.
        let user = serde_json::json!({ "name": "", "email": "" });
        assert_eq!(
            schema.sample("where", "Filter!", false),
            serde_json::json!({ "role": "ADMIN", "user": user, "after": 0 })
        );
        // Random: the same shape, each value of its type, a string as its name suggests.
        let random = schema.sample("where", "Filter!", true);
        assert!(["ADMIN", "GUEST"].contains(&random["role"].as_str().unwrap()));
        assert!(random["after"].is_u64(), "{random}");
        assert!(
            random["user"]["email"].as_str().unwrap().contains('@'),
            "{random}"
        );
        assert!(random.get("and").is_none() && random.get("not").is_none());
        // GraphQL names are camelCase.
        assert!(crate::grpc::text_for("workEmail").contains('@'));
        assert_eq!(
            schema.sample("users", "[UserInput!]", false),
            serde_json::json!([user])
        );
        assert!(schema.is_input("[Filter!]!") && !schema.is_input("User"));
    }

    /// The form edits one member of the JSON text and leaves the rest as typed: an
    /// unquoted `{{n}}` (a number filled in when sent) survives, the objects on the way are
    /// made (a null one too), and what isn't an object is refused rather than overwritten.
    #[test]
    fn a_member_is_set_deep_in_the_text_and_the_rest_kept() {
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let city = path(&["input", "address", "city"]);
        let text = "{\n  \"n\": {{n}},\n  \"input\": null\n}";
        let set = set_member(text, &city, Some("\"Oslo\"".into())).unwrap();
        assert_eq!(
            set,
            "{\n  \"n\": {{n}},\n  \"input\": {\n    \"address\": {\n      \"city\": \"Oslo\"\n    }\n  }\n}"
        );
        let back = set_member(&set, &city, None).unwrap();
        assert_eq!(
            back,
            "{\n  \"n\": {{n}},\n  \"input\": {\n    \"address\": {}\n  }\n}"
        );
        let a = path(&["a"]);
        assert_eq!(
            set_member("", &a, Some("1".into())).unwrap(),
            "{\n  \"a\": 1\n}"
        );
        assert_eq!(set_member("{\"a\": 1}", &a, None).unwrap(), "");
        assert!(set_member("{\"a\": 1}", &path(&["a", "b"]), Some("1".into())).is_none());
    }

    #[test]
    fn introspection_result_becomes_root_fields_with_sdl_types() {
        let schema = parse(&sample()).unwrap();
        let users = &schema.query[0];
        assert_eq!(
            (users.ty.as_str(), users.base.as_str()),
            ("[User!]!", "User")
        );
        assert_eq!(schema.query[1].args, [("id".to_owned(), "ID!".to_owned())]);
        assert!(schema.mutation.is_empty());
        assert!(
            parse(r#"{"errors":[{"message":"introspection disabled"}]}"#)
                .unwrap_err()
                .contains("introspection disabled")
        );
    }

    fn path(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// Typing in the query offers the fields of the selection set the cursor (`|`) is in,
    /// down any path and through aliases, arguments, fragments and the `{ }` shorthand;
    /// those starting with what's typed come first. Nothing where no field goes.
    #[test]
    fn fields_complete_where_the_cursor_is() {
        let schema = parse(&sample()).unwrap();
        let complete = |q: &str| {
            let at = q.find('|').unwrap();
            schema.complete(&q.replace('|', ""), at)
        };
        let names = |q: &str| -> Vec<String> {
            let list = complete(q).unwrap_or_else(|| panic!("nothing for {q}")).1;
            list.into_iter().map(|(name, _)| name).collect()
        };
        let (start, list) = complete("query { us| }").unwrap();
        assert_eq!(start, 8, "the word typed is what's replaced");
        assert_eq!(
            list,
            [
                ("users".to_owned(), "(first: Int) [User!]!".to_owned()),
                ("user".to_owned(), "(id: ID!) User".to_owned()),
            ]
        );
        assert_eq!(names("{ user(id: 1) { n| } }"), ["name", "friends"]);
        let deep = "query Q($id: ID!) {\n  me: user(id: $id) @include(if: true) {\n    friends { i| }\n  }\n}";
        assert_eq!(names(deep), ["id", "friends"]);
        assert_eq!(names("fragment F on User { ro| }"), ["role"]);
        assert_eq!(names("{ users { ... on User { na| } } }"), ["name"]);
        assert_eq!(names("{ users { ...F id } versi| }"), ["version"]);

        // Starting with what's typed outranks containing it, whatever the schema's order.
        let field = |name: &str| serde_json::json!({ "name": name, "args": [], "type": named("SCALAR", "ID") });
        let ranked = serde_json::json!({ "data": { "__schema": {
            "queryType": { "name": "Query" },
            "types": [{ "kind": "OBJECT", "name": "Query", "fields": [field("valid"), field("id")] }]
        }}});
        let ranked = parse(&ranked.to_string()).unwrap();
        let (_, list) = ranked.complete("{ i }", 3).unwrap();
        assert_eq!(
            list.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["id", "valid"]
        );

        for nothing in [
            "{ user(i| ) { id } }",
            "{ user(id: \"us|\") }",
            "{\n  # us|\n}",
            "{ users { ...Fr| } }",
            "{ users { id @sk| } }",
            "query ($fi|: Int) { users { id } }",
            "{ user| }",
            "qu|",
            "subscription { us| }",
            "{ nope { i| } }",
            "{ users { | } }",
        ] {
            assert_eq!(complete(nothing), None, "{nothing}");
        }
    }

    #[test]
    fn clicking_a_field_writes_a_runnable_operation_with_variables() {
        let schema = parse(&sample()).unwrap();
        let (text, vars) = schema
            .operation(Operation::Query, &path(&["user"]))
            .unwrap();
        assert_eq!(
            text,
            "query User($id: ID!) {\n  user(id: $id) {\n    id\n    name\n    role\n  }\n}\n"
        );
        assert_eq!(vars, "{\n  \"id\": null\n}");
        // Scalar results take no selection set; nested object fields are left out, enums
        // (leaves too) are in.
        let (text, vars) = schema
            .operation(Operation::Query, &path(&["version"]))
            .unwrap();
        assert_eq!(text, "query Version {\n  version\n}\n");
        assert_eq!(vars, "");
    }

    /// Subscriptions are a root of their own: one clicked is written as a `subscription`,
    /// which the request then streams. They weren't asked for, so never listed.
    #[test]
    fn subscription_fields_are_a_root_of_their_own() {
        assert!(INTROSPECTION.contains("subscriptionType { name }"));
        let json = serde_json::json!({ "data": { "__schema": {
            "queryType": { "name": "Query" },
            "subscriptionType": { "name": "Subscription" },
            "types": [
                { "kind": "OBJECT", "name": "Query", "fields": [
                    { "name": "version", "args": [], "type": named("SCALAR", "String") }
                ]},
                { "kind": "OBJECT", "name": "Subscription", "fields": [
                    { "name": "ticks", "args": [], "type": named("SCALAR", "Int") }
                ]}
            ]
        }}});
        let schema = parse(&json.to_string()).unwrap();
        let names: Vec<_> = schema.subscription.iter().map(|f| &f.name).collect();
        assert_eq!(names, ["ticks"]);
        let (text, _) = schema
            .operation(Operation::Subscription, &path(&["ticks"]))
            .unwrap();
        assert_eq!(text, "subscription Ticks {\n  ticks\n}\n");
        assert!(is_subscription(&text));
        // A root, not one of the types listed below them.
        assert!(schema.listed().all(|(name, _)| name != "Subscription"));
    }

    /// Only the keywords at the top are operations: a field or argument called `query`, a
    /// comment, a string and an anonymous operation aren't names to pick.
    #[test]
    fn operation_names_are_the_named_operations_at_the_top() {
        // `query name` inside braces: two fields, the first one called `query`.
        let doc = "# query Comment { x }\nfragment F on Query { query name }\n\
            query A($q: String = \"query Z\") { search(query: $q) { query } }\n\
            mutation B { b }\nsubscription C { c }\n{ anonymous }";
        assert_eq!(operation_names(doc), ["A", "B", "C"]);
        assert_eq!(operation_name(doc, "C").as_deref(), Some("C"));
        // Renamed away: the first, since the server won't guess.
        assert_eq!(operation_name(doc, "Gone").as_deref(), Some("A"));
        assert_eq!(operation_name("query A { a }", "A"), None);
    }

    /// A query pasted on one line (from devtools, a log) reads as one field per line;
    /// only whitespace and commas change, so it runs the same.
    #[test]
    fn a_one_line_query_is_laid_out_one_field_per_line() {
        let one_line = "query Q($id: ID!, $n: Int = 2) { user(id: $id) { name ...F \
            friends(first: $n) @include(if: true) { id } ... on Admin { level } } } \
            fragment F on User { email }";
        let laid_out = "query Q($id: ID!, $n: Int = 2) {\n  user(id: $id) {\n    name\n    ...F\n    \
            friends(first: $n) @include(if: true) {\n      id\n    }\n    ... on Admin {\n      \
            level\n    }\n  }\n}\n\nfragment F on User {\n  email\n}";
        assert_eq!(pretty(one_line).as_deref(), Some(laid_out));
        assert_eq!(pretty(laid_out).as_deref(), Some(laid_out), "and stays so");
        // Objects and lists in arguments stay on the field's line.
        let args = r#"{ search(filter: {tags: ["a" "b"] min: -1}) { id } }"#;
        let expected = "{\n  search(filter: {tags: [\"a\", \"b\"], min: -1}) {\n    id\n  }\n}";
        assert_eq!(pretty(args).as_deref(), Some(expected));
        // A comment would be lost: left as it is.
        assert_eq!(pretty("{ a # why\n b }"), None);
        assert!(pretty("{ a(s: \"# not a comment\") }").is_some());
        // A string left open ends at its line: the line break stays, or it would swallow
        // what follows.
        let open = "{\n  a(s: \"open\n)\n}";
        assert_eq!(pretty("{ a(s: \"open\n) }").as_deref(), Some(open));
    }

    /// A field clicked at any depth brings only its path along, into the query being
    /// built: what's written stays as written (aliases, one-line style, strings with
    /// braces, comments), and every argument on the new part is declared and in the
    /// variables, so the query still runs.
    #[test]
    fn a_nested_click_adds_its_path_to_the_query() {
        let schema = parse(&sample()).unwrap();
        let add =
            |p: &[&str], q: &str, v: &str| schema.add(Operation::Query, &path(p), q, v).unwrap();

        let (q, v) = add(&["user", "role"], "", "");
        assert_eq!(
            q,
            "query User($id: ID!) {\n  user(id: $id) {\n    role\n  }\n}\n"
        );
        assert_eq!(v, "{\n  \"id\": null\n}");

        let (q, v2) = add(&["user", "friends", "name"], &q, &v);
        let nested = "query User($id: ID!) {\n  user(id: $id) {\n    role\n    friends {\n      name\n    }\n  }\n}\n";
        assert_eq!(q, nested);
        assert_eq!(v2, v, "nothing new to declare");
        assert_eq!(
            add(&["user", "friends", "name"], &q, &v),
            (q.clone(), v.clone()),
            "there already"
        );

        let (q, v) = add(&["users", "id"], &q, &v);
        assert_eq!(
            q,
            "query User($id: ID!, $first: Int) {\n  user(id: $id) {\n    role\n    friends {\n      name\n    }\n  }\n  users(first: $first) {\n    id\n  }\n}\n"
        );
        assert_eq!(v, "{\n  \"id\": null,\n  \"first\": null\n}");

        let one_line = "{ me: user(id: \"}\") { id } } # {";
        assert_eq!(
            add(&["user", "name"], one_line, "").0,
            "{ me: user(id: \"}\") { id name } } # {"
        );
        // The shorthand can't declare a variable; `query (…)` can.
        assert_eq!(
            add(&["users", "id"], one_line, ""),
            (
                "query ($first: Int) { me: user(id: \"}\") { id } users(first: $first) { id } } # {".into(),
                "{\n  \"first\": null\n}".into()
            )
        );
        assert_eq!(
            add(&["user", "name"], "query { user }", "").0,
            "query { user { name } }"
        );

        // A name already declared gets a number; values already given stay.
        let (q, v) = add(
            &["user", "id"],
            "query Q($id: String) {\n  version\n}\n",
            "{\"id\": \"x\"}",
        );
        assert_eq!(
            q,
            "query Q($id: String, $id2: ID!) {\n  version\n  user(id: $id2) {\n    id\n  }\n}\n"
        );
        assert_eq!(v, "{\n  \"id\": \"x\",\n  \"id2\": null\n}");

        // Nothing to add to (another kind of operation, or text that doesn't parse): the
        // path starts a new one.
        let fresh = schema.operation(Operation::Query, &path(&["user", "role"]));
        assert_eq!(Some(add(&["user", "role"], "mutation { x }", "")), fresh);
        assert_eq!(Some(add(&["user", "role"], "query { user(", "")), fresh);
    }

    /// A click fills in every level, not only the first: nested objects come with their
    /// own fields, down to SELECT_DEPTH. What would make the query invalid or endless is
    /// left out: a type already on the way in, a required argument, a union.
    #[test]
    fn a_clicked_field_selects_every_level_down() {
        let f = |name: &str, ty: Value| serde_json::json!({ "name": name, "args": [], "type": ty });
        let obj = |name: &str, fields: Value| serde_json::json!({ "kind": "OBJECT", "name": name, "fields": fields });
        let s = |name: &str| named("SCALAR", name);
        let o = |name: &str| named("OBJECT", name);
        let body = serde_json::json!({ "data": { "__schema": {
            "queryType": { "name": "Query" },
            "types": [
                obj("Query", serde_json::json!([f("me", o("User"))])),
                obj("User", serde_json::json!([
                    f("id", s("ID")),
                    f("address", o("Address")),
                    { "name": "posts", "args": [
                        { "name": "first", "type": wrap("NON_NULL", s("Int")) }
                    ], "type": o("Post") },
                    f("best", o("Post")),
                    f("boss", o("User")),
                    f("hit", named("UNION", "Hit")),
                ])),
                obj("Address", serde_json::json!([f("city", s("String")), f("geo", o("Geo"))])),
                obj("Geo", serde_json::json!([f("lat", s("Float")), f("deep", o("L4"))])),
                obj("L4", serde_json::json!([f("x", s("String")), f("y", o("L5"))])),
                obj("L5", serde_json::json!([f("z", s("String"))])),
                obj("Post", serde_json::json!([f("title", s("String")), f("author", o("User"))])),
                { "kind": "UNION", "name": "Hit", "fields": null },
                { "kind": "SCALAR", "name": "String", "fields": null },
            ]
        }}});
        let schema = parse(&body.to_string()).unwrap();
        let (text, _) = schema.operation(Operation::Query, &path(&["me"])).unwrap();
        assert_eq!(
            text,
            "query Me {
  me {
    id
    address {
      city
      geo {
        lat
        deep {
          x
        }
      }
    }
    best {
      title
    }
  }
}
"
        );
        assert!(
            schema
                .listed()
                .all(|(name, _)| name != "Hit" && name != "String"),
            "nothing to open in a union or scalar"
        );
    }

    /// Every type's fields can be looked at, not only the root ones: an object's fields,
    /// an input's fields and an enum's values; the root types aren't listed twice.
    #[test]
    fn every_type_shows_its_fields_or_values() {
        let schema = parse(&sample()).unwrap();
        let names = |fields: &[Field]| -> Vec<String> {
            fields
                .iter()
                .map(|f| format!("{}: {}", f.name, f.ty))
                .collect()
        };
        let listed: Vec<_> = schema.listed().map(|(n, t)| (n, t.kind.as_str())).collect();
        assert_eq!(
            listed,
            [
                ("Role", "ENUM"),
                ("User", "OBJECT"),
                ("UserInput", "INPUT_OBJECT")
            ]
        );
        assert_eq!(
            names(schema.fields_of("User").unwrap()),
            ["id: ID!", "name: String", "role: Role", "friends: [User!]!"]
        );
        assert_eq!(
            names(schema.fields_of("UserInput").unwrap()),
            ["name: String!", "email: String", "friend: UserInput"]
        );
        let role = schema.fields_of("Role").unwrap();
        assert_eq!(names(role), ["ADMIN: ", "GUEST: "]);
        assert_eq!(role[0].description, "Can do anything");
        assert!(
            schema.fields_of("String").is_none(),
            "a scalar has nothing to open"
        );
    }
}
