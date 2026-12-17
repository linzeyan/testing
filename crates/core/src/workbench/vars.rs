//! Finding, completing and encoding `{{variables}}` in text, whichever toolkit edits it.

use std::collections::HashMap;
use std::ops::Range;

use crate::i18n::t;
use crate::model::DYNAMIC;

pub const MAX_SUGGESTIONS: usize = 8;

pub fn is_known(name: &str, vars: &HashMap<String, String>) -> bool {
    vars.contains_key(name) || DYNAMIC.iter().any(|(n, _)| *n == name)
}

/// As JavaScript's encodeURIComponent: UTF-8 bytes as `%XX`, except letters, digits and
/// `-_.!~*'()`. (sigv4's `uri_encode` is RFC 3986's set, which escapes `!*'()` too.)
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => out.push(b as char),
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// As JavaScript's decodeURIComponent, which throws where this is `None`: a `%` without
/// two hex digits after it, or bytes that aren't UTF-8. `+` stays `+`.
pub fn decode_component(s: &str) -> Option<String> {
    let hex = |c: Option<u8>| (c? as char).to_digit(16);
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => (hex(bytes.next())? * 16 + hex(bytes.next())?) as u8,
            b => b,
        });
    }
    String::from_utf8(out).ok()
}

/// Each `{{name}}` in `text`, braces included, and whether the name is known.
pub fn var_spans(text: &str, vars: &HashMap<String, String>) -> Vec<(Range<usize>, bool)> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find("{{").map(|n| at + n) {
        let Some(close) = text[open + 2..].find("}}").map(|n| open + 2 + n) else {
            break;
        };
        spans.push((
            open..close + 2,
            is_known(text[open + 2..close].trim(), vars),
        ));
        at = close + 2;
    }
    spans
}

pub fn name_char(c: char) -> bool {
    c.is_alphanumeric() || "_-.$".contains(c)
}

/// When the cursor (a char index) sits inside a `{{name`, returns (byte offset of `{{`,
/// byte offset of the cursor, end of the name, typed prefix). Inside a closed `{{name}}`
/// the end is the name's, so a pick replaces all of it rather than splicing in before the
/// rest (`{{URL_Member}}RL_Middleware}}`). In an unclosed `{{` it's the cursor: the text
/// after it (`{{|api.example.com`) isn't a name being typed.
pub fn completion_context(text: &str, cursor: usize) -> Option<(usize, usize, usize, String)> {
    let byte = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(i, _)| i);
    let before = &text[..byte];
    let open = before.rfind("{{")?;
    let prefix = &before[open + 2..];
    if !prefix.chars().all(name_char) {
        return None;
    }
    let rest = &text[byte..];
    let tail = rest.find(|c| !name_char(c)).unwrap_or(rest.len());
    let end = if rest[tail..].starts_with("}}") {
        byte + tail
    } else {
        byte
    };
    Some((open, byte, end, prefix.to_owned()))
}

/// What a `{{` at `open` offers, and which entry is the variable already there. Typing
/// filters by what's before the cursor. A click into a finished `{{name}}` of a known
/// variable is a pick of another one: every variable is offered, not only those sharing
/// the part before the click, with the current one selected.
pub fn var_suggestions(
    text: &str,
    (open, end, prefix): (usize, usize, &str),
    vars: &HashMap<String, String>,
) -> (Vec<(String, String)>, Option<usize>) {
    let name = &text[open + 2..end];
    if text[end..].starts_with("}}") && is_known(name, vars) {
        let all = suggest("", vars, usize::MAX);
        let current = all.iter().position(|(n, _)| n == name);
        return (all, current);
    }
    (suggest(prefix, vars, MAX_SUGGESTIONS), None)
}

/// Defined variables first, then dynamic ones; within each, prefix matches rank above
/// substring matches.
pub fn suggest(
    prefix: &str,
    vars: &HashMap<String, String>,
    limit: usize,
) -> Vec<(String, String)> {
    let prefix = prefix.to_lowercase();
    let mut out: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .chain(DYNAMIC.iter().map(|(n, d)| (n.to_string(), d.to_string())))
        .filter(|(n, _)| n.to_lowercase().contains(&prefix))
        .collect();
    out.sort_by_key(|(n, _)| {
        let lower = n.to_lowercase();
        // With ~120 dynamic names nearly any letter is a substring hit, so `{{email` has
        // to reach `$randomEmail` as a prefix match or it falls past the cut.
        let bare = lower.trim_start_matches('$');
        let starts = [&lower[..], bare, bare.trim_start_matches("random")]
            .iter()
            .any(|w| w.starts_with(&prefix));
        // The user's own names come first: one of them is what's meant far more often.
        (n.starts_with('$'), !starts, lower)
    });
    out.truncate(limit);
    out
}

/// Words containing what's typed, those starting with it first, else in list order. Nothing
/// for an empty field (the list would cover the rows below) or a finished word.
pub fn suggest_words(text: &str, words: &[(&str, &'static str)]) -> Vec<(String, String)> {
    let typed = text.trim().to_lowercase();
    if typed.is_empty() || words.iter().any(|(w, _)| w.to_lowercase() == typed) {
        return Vec::new();
    }
    let mut out: Vec<(String, String)> = words
        .iter()
        .filter(|(w, _)| w.to_lowercase().contains(&typed))
        .map(|(w, d)| (w.to_string(), t(d).to_owned()))
        .collect();
    out.sort_by_key(|(w, _)| !w.to_lowercase().starts_with(&typed));
    out.truncate(MAX_SUGGESTIONS);
    out
}

/// Replaces what's between `{{` and `end` with `name}}` (reusing a `}}` already at `end`)
/// and returns the char index just past the closing braces.
pub fn insert(text: &mut String, open: usize, end: usize, name: &str) -> usize {
    let close = if text[end..].starts_with("}}") {
        ""
    } else {
        "}}"
    };
    text.replace_range(open + 2..end, &format!("{name}{close}"));
    text[..open + 2 + name.len() + 2].chars().count()
}

pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_triggers_only_inside_an_open_placeholder() {
        let text = "https://{{ho";
        assert_eq!(
            completion_context(text, text.chars().count()),
            Some((8, 12, 12, "ho".into()))
        );
        assert_eq!(completion_context("{{host}}/x", 10), None);
        assert_eq!(completion_context("{{a b", 5), None);
        // Char index, not byte index: CJK before the placeholder must not shift it.
        assert_eq!(
            completion_context("名稱{{to", 6),
            Some((6, 10, 10, "to".into()))
        );
    }

    /// The reported case: a click between U and R of `{{URL_Middleware}}` and a pick of
    /// URL_Member gave `{{URL_Member}}RL_Middleware}}`. Inside a closed placeholder the
    /// whole name goes; in an unclosed one the text after the cursor isn't the name's.
    #[test]
    fn a_pick_inside_a_placeholder_replaces_the_whole_name() {
        let mut t = "{{URL_Middleware}}/v1".to_owned();
        let (open, _, end, prefix) = completion_context(&t, 3).unwrap();
        assert_eq!((open, end, prefix.as_str()), (0, 16, "U"));
        let at = insert(&mut t, open, end, "URL_Member");
        assert_eq!((t.as_str(), at), ("{{URL_Member}}/v1", 14));

        let t = "https://{{api.example.com/v1";
        let (_, cursor, end, _) = completion_context(t, 10).unwrap();
        assert_eq!(end, cursor, "no `}}`: nothing after the cursor is replaced");
    }

    /// Clicking into a defined `{{name}}` is picking another variable: all of them are
    /// offered, wherever the click was, not only those sharing the text before it.
    #[test]
    fn a_click_into_a_known_placeholder_offers_every_variable() {
        let vars = HashMap::from([
            ("URL_Middleware".to_owned(), "m".to_owned()),
            ("URL_Member".to_owned(), "a".to_owned()),
            ("token".to_owned(), "t".to_owned()),
        ]);
        let text = "{{URL_Middleware}}";
        for click in [3, 10, 16] {
            let (open, _, end, prefix) = completion_context(text, click).unwrap();
            let (list, current) = var_suggestions(text, (open, end, &prefix), &vars);
            let names: Vec<_> = list.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(names[..3], ["token", "URL_Member", "URL_Middleware"]);
            assert_eq!(
                current,
                Some(2),
                "the one there is selected, click at {click}"
            );
            assert!(
                names.len() > MAX_SUGGESTIONS,
                "dynamic ones too, scrolled to"
            );
        }
        // An undefined name is still being typed: filtered by what's before the cursor.
        let text = "{{URL_Mx}}";
        let (open, _, end, prefix) = completion_context(text, 7).unwrap();
        let (list, current) = var_suggestions(text, (open, end, &prefix), &vars);
        assert_eq!((list[0].0.as_str(), current), ("URL_Member", None));
    }

    /// What a browser's encodeURIComponent/decodeURIComponent give, so a value encoded here
    /// is what a server or a pm.* script expects; where JavaScript throws, nothing changes.
    #[test]
    fn uri_components_encode_and_decode_as_javascript_does() {
        let plain = "a b&c/d?=#+:@,;$é€😀-_.!~*'()";
        let encoded =
            "a%20b%26c%2Fd%3F%3D%23%2B%3A%40%2C%3B%24%C3%A9%E2%82%AC%F0%9F%98%80-_.!~*'()";
        assert_eq!(encode_component(plain), encoded);
        assert_eq!(decode_component(encoded).as_deref(), Some(plain));
        // Lower-case hex, reserved characters and a literal `+` decode as JavaScript does.
        assert_eq!(decode_component("%c3%a9%2F+").as_deref(), Some("é/+"));
        for bad in ["%", "50%", "%2", "%zz", "%+1", "%E2%82", "%C3%28"] {
            assert_eq!(decode_component(bad), None, "{bad}");
        }
    }

    #[test]
    fn insert_completes_the_name_and_reuses_closing_braces() {
        let mut t = "x/{{ho/y".to_owned();
        let at = insert(&mut t, 2, 6, "host");
        assert_eq!((t.as_str(), at), ("x/{{host}}/y", 10));
        let mut t = "{{ho}}".to_owned();
        assert_eq!(insert(&mut t, 0, 4, "host"), 8);
        assert_eq!(t, "{{host}}");
    }

    #[test]
    fn suggestions_rank_defined_prefix_matches_first() {
        let vars = HashMap::from([
            ("token".to_owned(), "abc".to_owned()),
            ("authToken".to_owned(), "x".to_owned()),
        ]);
        let names: Vec<_> = (suggest("t", &vars, MAX_SUGGESTIONS).into_iter())
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names[..2], ["token".to_owned(), "authToken".to_owned()]);
        assert!(names.contains(&"$timestamp".to_owned()));
        let names: Vec<_> = suggest("email", &vars, MAX_SUGGESTIONS)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names[0], "$randomEmail", "{names:?}");
    }

    #[test]
    fn words_complete_by_substring_and_go_quiet_once_typed_out() {
        let words = [("Accept", ""), ("X-Content-Id", ""), ("Content-Type", "")];
        let names = |t| -> Vec<_> {
            suggest_words(t, &words)
                .into_iter()
                .map(|(w, _)| w)
                .collect()
        };
        assert_eq!(names("content"), ["Content-Type", "X-Content-Id"]);
        assert_eq!(names("type"), ["Content-Type"]);
        assert!(names("").is_empty());
        assert!(
            names("content-type").is_empty(),
            "a finished word needs no list"
        );
    }
}
