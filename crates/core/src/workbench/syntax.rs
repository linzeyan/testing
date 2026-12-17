//! Splitting code into keywords, strings, comments and the like, for any toolkit to colour.
//! One small scanner serves every language, told only its keywords, comments and quotes; a
//! grammar engine (syntect) would add megabytes for colours nobody reads more closely.

use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A string before a colon: an object key.
    Key,
    Str,
    Num,
    /// true, false, null and the like.
    Lit,
    Keyword,
    Comment,
    Punct,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lang {
    Json,
    JavaScript,
    GraphQl,
    Xml,
    Python,
    Go,
    Ruby,
    Shell,
    /// Java, C#, Kotlin, Swift, Rust, PHP: close enough to share a list.
    CLike,
    /// A request URL: only its path variables are coloured.
    Url,
}

/// The language of a snippet target (`codegen::targets`); none for raw HTTP.
pub fn of_target(target: &str) -> Option<Lang> {
    let first = target.split(' ').next().unwrap_or_default();
    Some(match first {
        "cURL" | "wget" | "HTTPie" | "PowerShell" | "websocat" | "mosquitto" | "grpcurl" => {
            Lang::Shell
        }
        "Python" => Lang::Python,
        "JavaScript" | "Node.js" => Lang::JavaScript,
        "Go" => Lang::Go,
        "Ruby" => Lang::Ruby,
        "HTTP" => return None,
        _ => Lang::CLike,
    })
}

struct Spec {
    keywords: &'static [&'static str],
    literals: &'static [&'static str],
    /// Line comments; `#` only starts one at the start of a line or after a space, so a
    /// URL's `#fragment` stays a URL.
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static [u8],
    /// XML: the name after `<` or `</` is a tag.
    tags: bool,
}

const JS_WORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "of",
    "return",
    "switch",
    "this",
    "throw",
    "try",
    "typeof",
    "var",
    "while",
    "yield",
    "require",
    // TypeScript's, as scripts may be TypeScript. Not `type`, which JavaScript uses as a
    // name all the time.
    "as",
    "enum",
    "implements",
    "interface",
    "keyof",
    "namespace",
    "readonly",
    "satisfies",
];

fn spec(lang: Lang) -> Spec {
    let c = |keywords, literals| Spec {
        keywords,
        literals,
        line: &["//"],
        block: Some(("/*", "*/")),
        quotes: b"\"'`",
        tags: false,
    };
    match lang {
        Lang::Json => Spec {
            line: &[],
            block: None,
            quotes: b"\"",
            ..c(&[], &["true", "false", "null"])
        },
        Lang::JavaScript => c(JS_WORDS, &["true", "false", "null", "undefined"]),
        Lang::GraphQl => Spec {
            line: &["#"],
            block: None,
            quotes: b"\"",
            ..c(
                &[
                    "query",
                    "mutation",
                    "subscription",
                    "fragment",
                    "on",
                    "type",
                    "input",
                    "enum",
                    "schema",
                    "interface",
                    "union",
                    "scalar",
                    "extend",
                    "implements",
                ],
                &["true", "false", "null"],
            )
        },
        Lang::Xml => Spec {
            line: &[],
            block: Some(("<!--", "-->")),
            quotes: b"\"'",
            tags: true,
            ..c(&[], &[])
        },
        Lang::Python => Spec {
            line: &["#"],
            block: None,
            quotes: b"\"'",
            ..c(
                &[
                    "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                    "del", "elif", "else", "except", "finally", "for", "from", "if", "import",
                    "in", "is", "lambda", "not", "or", "pass", "raise", "return", "try", "while",
                    "with", "yield",
                ],
                &["True", "False", "None"],
            )
        },
        Lang::Go => c(
            &[
                "break",
                "case",
                "chan",
                "const",
                "continue",
                "default",
                "defer",
                "else",
                "for",
                "func",
                "go",
                "if",
                "import",
                "interface",
                "map",
                "package",
                "range",
                "return",
                "select",
                "struct",
                "switch",
                "type",
                "var",
            ],
            &["true", "false", "nil"],
        ),
        Lang::Ruby => Spec {
            line: &["#"],
            block: None,
            quotes: b"\"'",
            ..c(
                &[
                    "begin", "class", "def", "do", "else", "elsif", "end", "if", "module",
                    "require", "rescue", "return", "then", "unless", "while", "yield",
                ],
                &["true", "false", "nil"],
            )
        },
        Lang::Shell => Spec {
            line: &["#"],
            block: None,
            quotes: b"\"'",
            ..c(
                &[
                    "curl", "wget", "http", "if", "then", "else", "fi", "for", "do", "done",
                    "export",
                ],
                &["true", "false", "$true", "$false", "$null"],
            )
        },
        Lang::CLike => c(
            &[
                "async",
                "await",
                "catch",
                "class",
                "const",
                "else",
                "final",
                "fn",
                "for",
                "fun",
                "func",
                "if",
                "import",
                "let",
                "match",
                "mut",
                "namespace",
                "new",
                "package",
                "private",
                "pub",
                "public",
                "return",
                "static",
                "throws",
                "try",
                "use",
                "using",
                "val",
                "var",
                "void",
                "while",
                "function",
                "echo",
            ],
            &["true", "false", "null", "nil", "None", "Some", "Ok", "Err"],
        ),
        Lang::Url => unreachable!("tokens() colours URLs itself"),
    }
}

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$')
}

/// The coloured spans of `text`, in order; what's between them is plain. Every span starts
/// and ends at an ASCII byte or the end, so on a char boundary.
pub fn tokens(text: &str, lang: Lang) -> Vec<(Range<usize>, Kind)> {
    if lang == Lang::Url {
        let spans = crate::model::path_var_spans(text).into_iter();
        return spans.map(|r| (r, Kind::Key)).collect();
    }
    let spec = spec(lang);
    let b = text.as_bytes();
    let mut out: Vec<(Range<usize>, Kind)> = Vec::new();
    let mut i = 0;
    let line_end = |i: usize| text[i..].find('\n').map_or(b.len(), |n| i + n);
    while i < b.len() {
        let rest = &text[i..];
        let after_space = i == 0 || b[i - 1].is_ascii_whitespace();
        let (end, kind) = if (spec.line.iter())
            .any(|c| rest.starts_with(c) && (*c != "#" || after_space))
        {
            (line_end(i), Some(Kind::Comment))
        } else if let Some((open, close)) = spec.block.filter(|(open, _)| rest.starts_with(open)) {
            let body = &rest[open.len()..];
            let end = body
                .find(close)
                .map_or(b.len(), |n| i + open.len() + n + close.len());
            (end, Some(Kind::Comment))
        } else if spec.quotes.contains(&b[i]) {
            let quote = b[i];
            let mut j = i + 1;
            // Only a backtick string runs on past the line.
            while j < b.len() && b[j] != quote && (quote == b'`' || b[j] != b'\n') {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(b.len());
            let key = text[end..].trim_start_matches([' ', '\t']).starts_with(':');
            (
                end,
                Some(if key && !spec.tags {
                    Kind::Key
                } else {
                    Kind::Str
                }),
            )
        } else if b[i].is_ascii_digit() {
            // A digit inside a word never gets here: the word arm took the whole word.
            let n = b[i..]
                .iter()
                .position(|c| !(c.is_ascii_alphanumeric() || *c == b'.'));
            (n.map_or(b.len(), |n| i + n), Some(Kind::Num))
        } else if ident(b[i]) {
            let n = b[i..].iter().position(|c| !ident(*c));
            let end = n.map_or(b.len(), |n| i + n);
            let word = &text[i..end];
            let tag = spec.tags && (text[..i].ends_with('<') || text[..i].ends_with("</"));
            let kind = match () {
                _ if tag => Some(Kind::Keyword),
                _ if spec.literals.contains(&word) => Some(Kind::Lit),
                _ if spec.keywords.contains(&word) => Some(Kind::Keyword),
                _ => None,
            };
            (end, kind)
        } else if b[i].is_ascii_punctuation() {
            (i + 1, Some(Kind::Punct))
        } else {
            (i + 1, None)
        };
        // Never stall on a byte none of the arms consumed.
        let end = end.max(i + 1).min(b.len());
        if let Some(kind) = kind {
            match out.last_mut() {
                Some((r, k)) if *k == kind && r.end == i => r.end = end,
                _ => out.push((i..end, kind)),
            }
        }
        i = end;
        // Past a multi-byte char: a span must not start inside one.
        while i < b.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    out
}

/// JSON tokens on one row as (end byte, kind), for colouring. Works a row at a time, so
/// it never looks past what's on screen; a string that runs on past the row counts as a
/// value, since the colon that would make it a key isn't in sight.
pub fn json_tokens(row: &str, in_string: bool) -> Vec<(usize, Kind)> {
    let b = row.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let string_end = |mut i: usize| {
        while i < b.len() && b[i] != b'"' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        (i + 1).min(b.len())
    };
    if in_string {
        i = string_end(0);
        out.push((i, Kind::Str));
    }
    while i < b.len() {
        let (end, kind) = match b[i] {
            b'"' => {
                let end = string_end(i + 1);
                let rest = row[end..].trim_start();
                (
                    end,
                    if rest.starts_with(':') {
                        Kind::Key
                    } else {
                        Kind::Str
                    },
                )
            }
            b'-' | b'0'..=b'9' => {
                let n = b[i..]
                    .iter()
                    .position(|c| !matches!(c, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'));
                (n.map_or(b.len(), |n| i + n), Kind::Num)
            }
            b't' | b'f' | b'n' => {
                let n = b[i..].iter().position(|c| !c.is_ascii_alphabetic());
                (n.map_or(b.len(), |n| i + n), Kind::Lit)
            }
            _ => {
                let n = b[i..]
                    .iter()
                    .position(|c| matches!(c, b'"' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n'));
                (n.map_or(b.len(), |n| i + n), Kind::Punct)
            }
        };
        // Never stall on a byte none of the arms consumed.
        let end = end.max(i + 1).min(b.len());
        match out.last_mut() {
            Some((e, k)) if *k == kind => *e = end,
            _ => out.push((end, kind)),
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each span as (its text, kind), for reading the expectations.
    fn spans(text: &str, lang: Lang) -> Vec<(&str, Kind)> {
        let t = tokens(text, lang);
        t.into_iter()
            .map(|(r, k)| (&text[r], k))
            .filter(|(_, k)| *k != Kind::Punct)
            .collect()
    }

    #[test]
    fn json_keys_values_and_literals() {
        use Kind::*;
        assert_eq!(
            spans(r#"{"na\"me": "名字", "n": -1.5, "ok": true}"#, Lang::Json),
            [
                (r#""na\"me""#, Key),
                ("\"名字\"", Str),
                ("\"n\"", Key),
                ("1.5", Num),
                ("\"ok\"", Key),
                ("true", Lit)
            ]
        );
    }

    #[test]
    fn keywords_strings_and_comments_by_language() {
        use Kind::*;
        assert_eq!(
            spans("const x = 'a'; // why", Lang::JavaScript),
            [("const", Keyword), ("'a'", Str), ("// why", Comment)]
        );
        assert_eq!(
            spans("query Q($id: ID!) { user(id: $id) } # all", Lang::GraphQl),
            [("query", Keyword), ("# all", Comment)]
        );
        assert_eq!(
            spans("# note\nimport os\nx = None", Lang::Python),
            [("# note", Comment), ("import", Keyword), ("None", Lit)]
        );
        assert_eq!(
            spans("<a href=\"x\"><!-- c --></a>", Lang::Xml),
            [
                ("a", Keyword),
                ("\"x\"", Str),
                ("<!-- c -->", Comment),
                ("a", Keyword)
            ]
        );
        // Words that are keywords elsewhere, or inside a word, are not.
        assert_eq!(spans("format = iffy", Lang::Python), []);
    }

    /// A URL's fragment and a number inside a word aren't what they'd be on their own.
    #[test]
    fn a_hash_in_a_url_is_no_comment() {
        use Kind::*;
        assert_eq!(
            spans("curl https://x.test/#a 'b' # sent", Lang::Shell),
            [("curl", Keyword), ("'b'", Str), ("# sent", Comment)]
        );
        assert_eq!(spans("v2 = x1", Lang::Python), []);
    }

    #[test]
    fn spans_are_on_char_boundaries_and_unclosed_ones_end_with_the_text() {
        for text in ["\"名", "/* 註", "a 中 1", "`多\n行"] {
            for lang in [Lang::Json, Lang::JavaScript, Lang::Python] {
                for (r, _) in tokens(text, lang) {
                    assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
                    assert!(r.end <= text.len());
                }
            }
        }
    }

    /// Keys, strings, numbers and literals get their own colours, a quote inside a
    /// string doesn't end it, and a row that starts inside a string continues it.
    #[test]
    fn json_rows_are_tokenized_for_colour() {
        use Kind::*;
        let row = r#"  "k\"ey": "v,1", "n": -1.5e3, "t": [true, null]"#;
        let kinds: Vec<(&str, Kind)> = {
            let mut at = 0;
            (json_tokens(row, false).into_iter())
                .map(|(end, t)| (std::mem::replace(&mut at, end), end, t))
                .map(|(from, to, t)| (&row[from..to], t))
                .collect()
        };
        assert_eq!(
            kinds,
            [
                ("  ", Punct),
                (r#""k\"ey""#, Key),
                (": ", Punct),
                (r#""v,1""#, Str),
                (", ", Punct),
                (r#""n""#, Key),
                (": ", Punct),
                ("-1.5e3", Num),
                (", ", Punct),
                (r#""t""#, Key),
                (": [", Punct),
                ("true", Lit),
                (", ", Punct),
                ("null", Lit),
                ("]", Punct),
            ]
        );
        assert_eq!(json_tokens(r#"ue", 1"#, true)[0], (3, Str));
    }
}
