//! The response as the pane shows it: the body laid out in lines, folds, wrapping, find and the JSON/XML filter.

use std::collections::BTreeMap;

use super::tabs::RespTab;
use super::text::human_size;
use crate::http;
use crate::i18n::{t, tf};
use crate::model::Example;
use crate::script::TestResult;

/// `I` is the toolkit's handle to a decoded picture.
pub struct ResponseView<I> {
    pub head: http::Response,
    /// Body as displayed (pretty-printed when JSON); `head.body` is emptied to avoid a 2nd copy.
    pub text: String,
    /// A JSON body's other form for the Pretty/Raw switch: as received while `text` is
    /// pretty, and the other way round. None when the body isn't valid JSON.
    pub other: Option<String>,
    pub pretty: bool,
    /// Colour JSON tokens (also when it's cut and no longer parses).
    pub json: bool,
    pub raw_size: usize,
    pub line_starts: Vec<usize>,
    /// Visual rows for word wrap at a given width in columns, see `wrap_rows`.
    pub wrapped: Option<(usize, Vec<Row>)>,
    /// Folded JSON blocks, opening line → closing line (0-based).
    pub folds: BTreeMap<usize, usize>,
    /// A binary body or an SVG decoded for the preview, with its size in pixels; on first
    /// show.
    pub image: Option<Result<(I, [u32; 2]), String>>,
    /// An SVG drawn rather than shown as text.
    pub preview: bool,
    /// A PDF's page on show (0-based) and its number of pages, known once drawn.
    pub page: usize,
    pub pages: usize,
    pub find: Find,
    /// The JSON filter as typed, the one `text` shows the result of, and why it can't apply.
    pub filter: String,
    pub applied: String,
    pub filter_error: String,
    /// The body as shown before a filter replaced `text`.
    pub unfiltered: Option<String>,
    /// What its Set-Cookie headers set, read once: Max-Age counts from when it came.
    pub cookies: Vec<crate::cookies::Row>,
    /// Over `LARGE_BODY`: `text` is the body as received, not laid out until "Show
    /// anyway"; true if its type is one shown raw.
    pub held: Option<bool>,
}

impl Find {
    /// The options stay as they were, as in an editor's find.
    pub fn close(&mut self) {
        *self = Find {
            case: self.case,
            word: self.word,
            regex: self.regex,
            ..Default::default()
        };
    }

    /// Finds the query in `text` again when it or an option changed since the last time,
    /// from the first hit; true if it did.
    pub fn search(&mut self, text: &str) -> bool {
        let wanted = (self.query.clone(), self.case, self.word, self.regex);
        if wanted == self.searched {
            return false;
        }
        // Searched in place: lowercasing a copy of a 16 MiB body per keystroke was a
        // 16 MiB allocation each time.
        let built = pattern(&self.query, self.case, self.word, self.regex);
        (self.hits, self.error) = match built {
            _ if self.query.is_empty() => (Vec::new(), None),
            Ok(re) => (hits(&re, text), None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        self.searched = wanted;
        self.current = 0;
        self.scroll = !self.hits.is_empty();
        true
    }

    /// To the next hit, or the one before, round the ends.
    pub fn step(&mut self, back: bool) {
        let n = self.hits.len();
        if n == 0 {
            return;
        }
        self.current = match back {
            true => (self.current + n - 1) % n,
            false => (self.current + 1) % n,
        };
        self.scroll = true;
    }

    /// "2/3", "1/10000+" past `MAX_HITS`; None before anything is typed or for a bad pattern.
    pub fn count(&self) -> Option<String> {
        if self.error.is_some() || self.query.is_empty() {
            return None;
        }
        Some(hit_count(self.current, self.hits.len()))
    }
}

/// "2/3" for the second of three hits, "0/0" for none, "1/10000+" past `MAX_HITS`.
pub fn hit_count(current: usize, hits: usize) -> String {
    let more = if hits == MAX_HITS { "+" } else { "" };
    format!("{}/{hits}{more}", (current + 1).min(hits))
}

/// As long as `hit_count` gets while stepping through so many hits, or through a few
/// thousand: with this much room kept, the buttons after it stay where they are.
pub fn count_room(hits: usize) -> String {
    let more = if hits == MAX_HITS { "+" } else { "" };
    format!("{hits:0>4}/{hits:0>4}{more}")
}

/// Enough to step through: one letter in a 16 MiB body would otherwise keep millions of
/// 8-byte offsets. The code editors' find stops there too.
pub const MAX_HITS: usize = 10_000;

/// The find box's pattern as a regex: escaped unless it is one, whole words by ASCII
/// boundaries (Unicode ones push the regex crate off its fast engine on non-ASCII text).
pub fn pattern(
    query: &str,
    case: bool,
    word: bool,
    regex: bool,
) -> Result<regex::Regex, regex::Error> {
    let pattern = match regex {
        true => query.to_owned(),
        false => regex::escape(query),
    };
    let pattern = match word {
        true => format!(r"(?-u:\b)(?:{pattern})(?-u:\b)"),
        false => pattern,
    };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case)
        .build()
}

/// Every non-empty match, up to `MAX_HITS`: empty ones (`a*`) would mark every position.
pub fn hits(re: &regex::Regex, text: &str) -> Vec<std::ops::Range<usize>> {
    (re.find_iter(text).filter(|m| !m.is_empty()))
        .map(|m| m.range())
        .take(MAX_HITS)
        .collect()
}

impl<I> Shown<I> {
    /// A tab from the previous run may not exist in this one: the body then, so the tab
    /// strip and the body's tools agree with what is shown.
    pub fn fit(&self, tab: RespTab) -> RespTab {
        let view = self.result.as_ref().ok();
        match tab {
            RespTab::Console if self.logs.is_empty() => RespTab::Body,
            RespTab::Headers if view.is_none() => RespTab::Body,
            RespTab::Cookies if view.is_none_or(|v| v.cookies.is_empty()) => RespTab::Body,
            RespTab::Timeline if view.is_none_or(|v| v.head.sent.method.is_empty()) => {
                RespTab::Body
            }
            t => t,
        }
    }
}

impl<I> ResponseView<I> {
    /// The response as an example of the request: the body as received, not as filtered.
    pub fn example(&self) -> Example {
        let h = &self.head;
        let content_type = (h.headers.iter())
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        Example {
            name: format!("{} {}", h.status, h.reason).trim().to_owned(),
            status: h.status,
            content_type,
            body: self.unfiltered.clone().unwrap_or_else(|| self.text.clone()),
        }
    }

    /// What Copy says it copies on `tab`; None where there's nothing to copy as one text
    /// (a picture, or Cookies, Tests and Console, which copy row by row).
    pub fn copy_label(&self, tab: RespTab) -> Option<&'static str> {
        match tab {
            RespTab::Timeline => Some(t("Copy the timeline")),
            RespTab::Headers => Some(t("Copy the headers")),
            RespTab::Body if self.head.bytes.is_none() => Some(t("Copy body")),
            _ => None,
        }
    }

    /// The text Copy puts on the clipboard on `tab`, and what the status bar says then.
    pub fn copied(&self, tab: RespTab) -> (String, &'static str) {
        match tab {
            RespTab::Timeline => (self.head.timeline(), t("Copied the timeline")),
            RespTab::Headers => {
                let lines = (self.head.headers.iter()).map(|(k, v)| format!("{k}: {v}\n"));
                (lines.collect(), t("Copied the headers"))
            }
            _ => (self.text.clone(), t("Copied the body")),
        }
    }

    /// The size as the bar shows it, what its hover says (headers and body as received,
    /// before any re-indenting) and whether only the body's start was kept.
    pub fn size_details(&self) -> (String, String, bool) {
        let h = &self.head;
        let headers: usize = (h.headers.iter()).map(|(k, v)| k.len() + v.len() + 4).sum();
        let sizes = tf(
            "Headers {}\nBody {}",
            &[&human_size(headers), &human_size(self.raw_size)],
        );
        match h.truncated {
            true => (
                tf("{} (cut)", &[&human_size(self.raw_size)]),
                tf(
                    "{}\nOnly the first {} were kept, to save memory.",
                    &[&sizes, &human_size(self.raw_size)],
                ),
                true,
            ),
            false => (human_size(self.raw_size), sizes, false),
        }
    }
}

/// Where the time went, for the hover on it: connecting, waiting, downloading. None for a
/// response that wasn't timed that way (gRPC, a past one).
pub fn time_details(h: &http::Response) -> Option<String> {
    let waited = h.sent.waited?;
    let hops = match h.sent.hops.len() {
        0 => String::new(),
        1 => t(", the redirect included").into(),
        n => tf(", {} redirects included", &[&n]),
    };
    let connect: String = match h.sent.connect_phases() {
        Some(phases) => (phases.iter())
            .map(|(name, d)| format!("{name} {} ms\n", d.as_millis()))
            .collect(),
        None => t("Reused an open connection\n").into(),
    };
    let connected = waited.saturating_sub(h.sent.connect.unwrap_or_default());
    Some(tf(
        "{}Waiting (TTFB) {} ms{}\nDownload {} ms",
        &[
            &connect,
            &connected.as_millis(),
            &hops,
            &h.elapsed.saturating_sub(waited).as_millis(),
        ],
    ))
}

impl<I> ResponseView<I> {
    pub fn set_pretty(&mut self, pretty: bool) {
        if pretty == self.pretty {
            return;
        }
        let Some(other) = &mut self.other else { return };
        if let Some(body) = self.unfiltered.take() {
            self.text = body;
        }
        std::mem::swap(&mut self.text, other);
        self.pretty = pretty;
        self.apply_filter();
    }

    /// Shows what the filter selects in place of the body (pretty JSON); an empty filter
    /// brings the body back. Also re-derives what depends on `text`.
    pub fn apply_filter(&mut self) {
        self.applied = self.filter.clone();
        self.filter_error.clear();
        if let Some(body) = self.unfiltered.take() {
            self.text = body;
        }
        let query = self.filter.trim();
        if !query.is_empty() {
            // The filter bar is only there for JSON and XML, the bodies with a Pretty form.
            let picked = match self.json {
                true => serde_json::from_str(self.raw())
                    .map_err(|e| e.to_string())
                    .and_then(|json| crate::jsonpath::select(&json, query))
                    .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default()),
                false => crate::xpath::select(self.raw(), query)
                    .map(|xml| http::pretty_xml(&xml).unwrap_or(xml)),
            };
            match picked {
                Ok(shown) => self.unfiltered = Some(std::mem::replace(&mut self.text, shown)),
                Err(e) => self.filter_error = e,
            }
        }
        self.line_starts = line_starts(&self.text);
        self.wrapped = None;
        self.folds.clear();
        self.find = Find::default();
    }

    /// Lays a held body out as any other.
    pub fn reveal(&mut self) {
        let Some(raw) = self.held.take() else { return };
        if let Some(pretty) = prettified(&self.head, &self.text, self.json) {
            self.other = Some(std::mem::replace(&mut self.text, pretty));
            self.pretty = true;
        }
        self.line_starts = line_starts(&self.text);
        if raw {
            self.set_pretty(false);
        }
    }

    /// The body as the server sent it.
    pub fn raw(&self) -> &str {
        match (&self.other, self.pretty) {
            (Some(raw), true) => raw,
            _ => self.unfiltered.as_deref().unwrap_or(&self.text),
        }
    }
}

/// One visual row of a wrapped body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub start: usize,
    /// 1-based, on the first row of each line; 0 on the rows it wraps onto.
    pub line: u32,
    /// The row starts inside a JSON string, for colouring.
    pub in_string: bool,
}

/// Find-in-body state. Lives in the view; a resend carries the query over, not the hits.
#[derive(Default)]
pub struct Find {
    /// The find row shows under the response bar.
    pub open: bool,
    /// Put the cursor in the query on the next draw.
    pub focus: bool,
    pub query: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
    /// The query and options `hits` were computed for; recomputed only when they change.
    pub searched: (String, bool, bool, bool),
    /// Byte ranges of matches in `ResponseView::text`.
    pub hits: Vec<std::ops::Range<usize>>,
    /// Why the pattern can't be used.
    pub error: Option<String>,
    pub current: usize,
    /// Scroll the body to `current` on the next frame.
    pub scroll: bool,
}

/// What the response pane shows for the last run of the open request.
pub struct Shown<I> {
    pub result: Result<ResponseView<I>, String>,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    /// Its id in the request's response history.
    pub past: Option<i64>,
}

impl<I> Shown<I> {
    /// The body as sent, when the server said it is JSON.
    pub fn json_body(&self) -> Option<&str> {
        let view = self.result.as_ref().ok()?;
        let json = (view.head.headers.iter())
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("json"));
        json.then(|| view.raw())
    }
}

/// "application/json" from "application/json; charset=utf-8".
pub fn media_type(head: &http::Response) -> String {
    let value = (head.headers.iter())
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or("", |(_, v)| v.as_str());
    let media = value.split(';').next().unwrap_or_default();
    media.trim().to_ascii_lowercase()
}

/// As the user last chose for its content type: Raw if they switched to it.
/// Text bodies past this wait for "Show anyway", as in Insomnia: re-indenting, indexing
/// lines and colouring take a moment and a few copies of the body. Saving needs none of it.
pub const LARGE_BODY: usize = 5 << 20;

pub fn shown_view<I>(head: http::Response, raw_types: &[String]) -> ResponseView<I> {
    let raw = raw_types.contains(&media_type(&head));
    let mut view = into_view(head);
    match &mut view.held {
        Some(held) => *held = raw,
        None if raw => view.set_pretty(false),
        None => {}
    }
    view
}

pub fn prettified(head: &http::Response, body: &str, json: bool) -> Option<String> {
    let xml = !json && (head.headers.iter()).any(|(k, v)| k == "content-type" && v.contains("xml"));
    match (json, xml) {
        (true, _) => http::pretty_json(body),
        (_, true) => http::pretty_xml(body),
        _ => None,
    }
}

pub fn into_view<I>(mut head: http::Response) -> ResponseView<I> {
    let body = std::mem::take(&mut head.body);
    let raw_size = head.bytes.as_ref().map_or(body.len(), Vec::len);
    let json = head.is_json() || body.trim_start().starts_with(['{', '[']);
    let held = (head.bytes.is_none() && body.len() > LARGE_BODY).then_some(false);
    let pretty = match held {
        Some(_) => None,
        None => prettified(&head, &body, json),
    };
    let (text, other) = match pretty {
        Some(pretty) => (pretty, Some(body)),
        None => (body, None),
    };
    // Drawn first, as Postman's Preview does; Pretty and Raw show the XML.
    let preview = held.is_none() && head.bytes.is_none() && external_type(&head) == Some("svg");
    // The last redirect's target answered with these headers.
    let url = (head.sent.hops.last()).map_or(&head.sent.url, |(_, to)| to);
    let cookies = reqwest::Url::parse(url)
        .map(|url| crate::cookies::from_response(&head.headers, &url))
        .unwrap_or_default();
    ResponseView {
        cookies,
        head,
        line_starts: match held {
            Some(_) => Vec::new(),
            None => line_starts(&text),
        },
        held,
        text,
        pretty: other.is_some(),
        other,
        json,
        raw_size,
        wrapped: None,
        folds: BTreeMap::new(),
        image: None,
        preview,
        page: 0,
        pages: 0,
        find: Find::default(),
        filter: String::new(),
        applied: String::new(),
        filter_error: String::new(),
        unfiltered: None,
    }
}

/// Bodies up to this size are filtered as the path is typed; past it, each run re-parses a
/// big body (a transient several times its size), so Enter applies the filter instead.
pub const LIVE_FILTER_MAX: usize = 1 << 20;

pub const MAX_RECENT_FILTERS: usize = 10;

/// To the front, once.
pub fn remember(recent: &mut Vec<String>, path: &str) {
    recent.retain(|r| r != path);
    recent.insert(0, path.to_owned());
    recent.truncate(MAX_RECENT_FILTERS);
}

/// The line that closes the `{`/`[` ending line `open`, found by indentation: pretty JSON
/// puts the closing bracket at the opening line's indent. None if `open` opens nothing.
/// The JSONPath of the value on `line` (0-based) of pretty JSON (`http::pretty_json`: one
/// key or element per line), every array index as `[*]`: clicked on one item's field, the
/// filter shows that field of them all. None for the root, a closing bracket, or a key
/// neither quote can hold.
pub fn json_path_at(text: &str, line_starts: &[usize], line: usize) -> Option<String> {
    // Per open container: whether it's an array, and the step that led into it.
    let mut stack: Vec<(bool, String)> = Vec::new();
    for i in 0..=line {
        let end = line_starts.get(i + 1).copied().unwrap_or(text.len());
        let l = text.get(line_starts[i]..end)?.trim();
        if l.starts_with(['}', ']']) {
            stack.pop();
            if i == line {
                return None;
            }
            continue;
        }
        let step = match stack.last() {
            None => String::new(),
            Some((true, _)) => "[*]".to_owned(),
            Some((false, _)) => {
                // The key: a JSON string up to its unescaped closing quote.
                let mut close = None;
                let mut escaped = false;
                for (j, c) in l.char_indices().skip(1) {
                    match (escaped, c) {
                        (true, _) => escaped = false,
                        (false, '\\') => escaped = true,
                        (false, '"') => {
                            close = Some(j);
                            break;
                        }
                        _ => {}
                    }
                }
                let key: String = serde_json::from_str(l.get(..close? + 1)?).ok()?;
                let plain = !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_alphanumeric() || "_$-".contains(c))
                    && key != "*";
                match (plain, key.contains('\'')) {
                    (true, _) => format!(".{key}"),
                    (false, false) => format!("['{key}']"),
                    (false, true) if !key.contains('"') => format!("[\"{key}\"]"),
                    (false, true) => return None,
                }
            }
        };
        if i == line {
            if stack.is_empty() {
                return None;
            }
            let path: String = stack.iter().map(|(_, s)| s.as_str()).collect();
            return Some(format!("${path}{step}"));
        }
        if l.trim_end_matches(',').ends_with(['{', '[']) {
            stack.push((l.trim_end_matches(',').ends_with('['), step));
        }
    }
    None
}

pub fn fold_end(text: &str, line_starts: &[usize], open: usize) -> Option<usize> {
    let line = |i: usize| {
        let end = line_starts.get(i + 1).copied().unwrap_or(text.len());
        text[line_starts[i]..end].trim_end()
    };
    let indent = |l: &str| l.len() - l.trim_start().len();
    let head = line(open);
    if !head.ends_with(['{', '[']) {
        return None;
    }
    let depth = indent(head);
    (open + 1..line_starts.len())
        .take_while(|&i| indent(line(i)) >= depth)
        .find(|&i| indent(line(i)) == depth && line(i).trim_start().starts_with(['}', ']']))
}

/// Folded `(open, close)` lines as hidden ranges `(first, count)`: each fold hides the
/// lines after its opening one, its closing line included. Folds inside a folded one add
/// nothing.
pub fn hidden_ranges(folds: &BTreeMap<usize, usize>) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (&open, &close) in folds {
        if out.last().is_some_and(|&(first, n)| open < first + n) {
            continue;
        }
        out.push((open + 1, close - open));
    }
    out
}

/// The `shown`th visible line (or row), counting past hidden ranges.
pub fn unhide(hidden: &[(usize, usize)], shown: usize) -> usize {
    let mut i = shown;
    for &(first, n) in hidden {
        if i < first {
            break;
        }
        i += n;
    }
    i
}

pub fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .filter(|&i| i < text.len())
        .collect()
}

/// Cuts each line into rows of `cols` columns, counting East Asian characters as two
/// (they're drawn twice as wide). Monospace makes this exact enough to keep `show_rows`,
/// which wrapped labels of varying height wouldn't allow. One pass over the text.
// ponytail: "wide" is everything from U+1100 up; emoji and combining marks are off by one.
pub fn wrap_rows(text: &str, line_starts: &[usize], cols: usize) -> Vec<Row> {
    let mut rows = Vec::with_capacity(line_starts.len());
    let (mut in_string, mut escaped) = (false, false);
    for (n, &start) in line_starts.iter().enumerate() {
        let end = line_starts.get(n + 1).copied().unwrap_or(text.len());
        let line = text[start..end].trim_end_matches(['\n', '\r']);
        rows.push(Row {
            start,
            line: n as u32 + 1,
            in_string,
        });
        let mut used = 0;
        // Where the row can break between words instead: the start of its last word, the
        // columns before it and the string state there. Never in the indentation.
        let (mut word, mut text, mut prev) = (None, false, '\0');
        for (i, c) in line.char_indices() {
            let w = if c as u32 >= 0x1100 { 2 } else { 1 };
            if c != ' ' && prev == ' ' && text {
                word = Some((i, used, in_string));
            }
            // A space may hang past the edge, as in a browser.
            if used + w > cols && c != ' ' {
                let (at, before, in_string) = word.take().unwrap_or((i, used, in_string));
                rows.push(Row {
                    start: start + at,
                    line: 0,
                    in_string,
                });
                used -= before;
            }
            used += w;
            text |= c != ' ';
            prev = c;
            match c {
                _ if escaped => escaped = false,
                '\\' if in_string => escaped = true,
                '"' => in_string = !in_string,
                _ => {}
            }
        }
        // Valid JSON has no raw newline in a string; don't let a stray quote colour the rest.
        in_string = false;
    }
    rows
}

/// The file extension for a body a browser shows better than this pane: HTML, PDF, SVG.
pub fn external_type(head: &http::Response) -> Option<&'static str> {
    let content_type = (head.headers.iter())
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or("", |(_, v)| v.as_str());
    match content_type {
        c if c.contains("html") => Some("html"),
        c if c.contains("pdf") => Some("pdf"),
        c if c.contains("svg") => Some("svg"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_paths_of_lines_quote_odd_keys_and_skip_brackets() {
        let text =
            http::pretty_json(r#"{"a b":{"it's":[1,{"x.y":true}],"ok":{}},"z":[]}"#).unwrap();
        let starts = line_starts(&text);
        let paths: Vec<_> = (0..starts.len())
            .map(|i| json_path_at(&text, &starts, i))
            .collect();
        let want = [
            None,
            Some("$['a b']"),
            Some("$['a b'][\"it's\"]"),
            Some("$['a b'][\"it's\"][*]"),
            Some("$['a b'][\"it's\"][*]"),
            Some("$['a b'][\"it's\"][*]['x.y']"),
            None,
            None,
            Some("$['a b'].ok"),
            None,
            Some("$.z"),
            None,
        ];
        assert_eq!(paths, want.map(|p| p.map(String::from)), "{text}");
        // Each path selects what its line holds.
        let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        let x = crate::jsonpath::select(&doc, want[5].unwrap()).unwrap();
        assert_eq!(x, serde_json::json!([true]));
    }

    #[test]
    fn a_filter_used_again_moves_to_the_front_and_the_list_stays_short() {
        let mut recent = Vec::new();
        for i in 0..12 {
            remember(&mut recent, &format!("$.f{i}"));
        }
        remember(&mut recent, "$.f5");
        assert_eq!(recent.len(), MAX_RECENT_FILTERS);
        assert_eq!(&recent[..3], ["$.f5", "$.f11", "$.f10"]);
        assert_eq!(recent.iter().filter(|r| *r == "$.f5").count(), 1);
    }

    #[test]
    fn folds_map_visible_rows_past_hidden_ones() {
        let text = "{\n  \"a\": [\n    1\n  ],\n  \"b\": {}\n}";
        let starts = line_starts(text);
        assert_eq!(fold_end(text, &starts, 0), Some(5));
        assert_eq!(fold_end(text, &starts, 1), Some(3));
        // `{}` closes on its own line: nothing to fold.
        assert_eq!(fold_end(text, &starts, 4), None);
        let folds = BTreeMap::from([(0, 5), (1, 3)]);
        // The inner fold is inside the outer one and adds nothing.
        assert_eq!(hidden_ranges(&folds), [(1, 5)]);
        let folds = BTreeMap::from([(1, 3)]);
        let hidden = hidden_ranges(&folds);
        assert_eq!(hidden, [(2, 2)]);
        let shown: Vec<_> = (0..4).map(|v| unhide(&hidden, v)).collect();
        assert_eq!(shown, [0, 1, 4, 5]);
    }

    /// Wrapped rows keep `show_rows` usable: each holds at most `cols` columns (CJK
    /// counting two), only a line's first row is numbered, and a row cut inside a
    /// string knows it.
    #[test]
    fn long_lines_wrap_into_numbered_rows() {
        let text = "{\"a\": \"0123456789\"}\n中文中文中文\n";
        let rows = wrap_rows(text, &line_starts(text), 8);
        let shown: Vec<(&str, u32, bool)> = (0..rows.len())
            .map(|i| {
                let end = rows.get(i + 1).map_or(text.len(), |r| r.start);
                (
                    text[rows[i].start..end].trim_end(),
                    rows[i].line,
                    rows[i].in_string,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("{\"a\":", 1, false),
                ("\"0123456", 0, false),
                ("789\"}", 0, true),
                ("中文中文", 2, false),
                ("中文", 0, false),
            ]
        );
        // Between words when there's room, not inside one; never after the indentation, and
        // not before a space (it hangs instead).
        let text = "aa bbbb cc\n    aaaaaaaa\naaaaaa bb\n";
        let rows = wrap_rows(text, &line_starts(text), 6);
        let starts: Vec<usize> = rows.iter().map(|r| r.start).collect();
        assert_eq!(starts, [0, 3, 8, 11, 17, 24, 31]);
        let text = "\"aa bbbbbb\"";
        let rows = wrap_rows(text, &line_starts(text), 6);
        assert_eq!(
            (rows[1].start, rows[1].in_string),
            (4, true),
            "a word inside a string"
        );
    }
}
