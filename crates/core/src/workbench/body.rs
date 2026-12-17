//! The request body editor's choices: body types, the raw body's language, typed bytes.

use std::collections::HashMap;

use crate::i18n::{n_, tf};
use crate::model::{self, Body, KeyValue};
use crate::workbench::text::human_size;

/// The body types to pick, each with the Content-Type it goes out as: "Form" vs
/// "Multipart" said nothing. No GraphQL: that is a request type of its own (GRAPHQL), as
/// in hoppscotch and bruno.
pub const BODY_KINDS: [(&str, &str); 6] = [
    (n_("None"), ""),
    ("JSON", "application/json"),
    (n_("Text"), "text/plain"),
    (n_("Form"), "application/x-www-form-urlencoded"),
    (n_("Multipart"), "multipart/form-data"),
    (n_("Binary"), "application/octet-stream"),
];

/// Which of `BODY_KINDS` `body` is; `BODY_KINDS.len()` for a GraphQL query.
pub fn body_kind(body: &Body) -> usize {
    match body {
        Body::None => 0,
        Body::Json { .. } => 1,
        Body::Text { .. } => 2,
        Body::Form { .. } => 3,
        Body::Multipart { .. } => 4,
        // Base64 and hex are Binary too, typed instead of read from a file.
        Body::File { .. } | Body::Base64 { .. } | Body::Hex { .. } => 5,
        Body::GraphQL { .. } => BODY_KINDS.len(),
    }
}

/// Makes `body` the type `to` of `BODY_KINDS`. The type left is kept in `stash` (one per
/// request) for coming back to, as Postman keeps each mode's: one stray click on None
/// emptied a JSON body for good. JSON <-> Text moves the text instead, since that switch
/// is usually a content-type correction.
pub fn switch_body(body: &mut Body, to: usize, stash: &mut HashMap<usize, Body>) {
    let now = body_kind(body);
    if to == now {
        return;
    }
    let made = |text: String| match to {
        0 => Body::None,
        1 => Body::Json { text },
        2 => Body::Text { text },
        3 => Body::Form { fields: Vec::new() },
        4 => Body::Multipart { parts: Vec::new() },
        _ => Body::File {
            path: String::new(),
        },
    };
    *body = match std::mem::take(body) {
        Body::Json { text } | Body::Text { text } if matches!(to, 1 | 2) => made(text),
        old => {
            stash.insert(now, old);
            stash.remove(&to).unwrap_or_else(|| made(String::new()))
        }
    };
}

/// The raw body's languages and the Content-Type each sets; Text sends the default.
pub const RAW_TYPES: [(&str, &str); 4] = [
    ("Text", ""),
    ("XML", "application/xml"),
    ("HTML", "text/html"),
    ("JavaScript", "application/javascript"),
];

/// The raw body's language, from its Content-Type header row, as Postman imports come in:
/// one place to see and change it.
pub fn raw_type(headers: &[KeyValue]) -> &'static str {
    let typed = (headers.iter()).find(|h| h.enabled && h.key.eq_ignore_ascii_case("content-type"));
    let typed = typed.map(|h| h.value.to_lowercase()).unwrap_or_default();
    let shown = RAW_TYPES.iter().find(|(_, mime)| {
        !mime.is_empty() && typed.contains(&mime[mime.find('/').unwrap_or(0) + 1..])
    });
    shown.map_or("Text", |(label, _)| *label)
}

/// Sets the Content-Type header row to `mime`; none for plain text.
pub fn set_raw_type(headers: &mut Vec<KeyValue>, mime: &str) {
    headers.retain(|h| !h.key.eq_ignore_ascii_case("content-type"));
    if !mime.is_empty() {
        headers.push(KeyValue::new("Content-Type", mime));
    }
}

/// Binary's forms: a file's bytes, or bytes typed as Base64 or hex.
pub const BINARY_KINDS: [&str; 3] = [n_("File"), "Base64", "Hex"];

/// Which of `BINARY_KINDS` `body` is, if it's Binary.
pub fn binary_kind(body: &Body) -> Option<usize> {
    match body {
        Body::File { .. } => Some(0),
        Body::Base64 { .. } => Some(1),
        Body::Hex { .. } => Some(2),
        _ => None,
    }
}

/// `body` as the form `which` of `BINARY_KINDS`: switching between Base64 and hex writes
/// the same bytes the other way.
pub fn binary_switched(body: &Body, which: usize) -> Body {
    use base64::Engine as _;
    let typed = match body {
        Body::Base64 { text } | Body::Hex { text } => text.clone(),
        _ => String::new(),
    };
    // `{{variables}}` only decode once filled in: such text moves over as it is.
    let bytes = (body.typed_bytes())
        .and_then(Result::ok)
        .filter(|_| !typed.contains("{{"));
    match which {
        0 => Body::File {
            path: String::new(),
        },
        1 => Body::Base64 {
            text: bytes.map_or(typed, |b| {
                base64::engine::general_purpose::STANDARD.encode(b)
            }),
        },
        _ => Body::Hex {
            text: bytes.map_or(typed, |b| model::encode_hex(&b)),
        },
    }
}

/// Text past this gets no editor: egui lays out every character at about 300 bytes each
/// (a 10 MB body took 3.6 GB), which a machine with under 1 GB free can't hold.
pub const MAX_EDIT: usize = 128 * 1024;

/// For text too big to edit: what to say in place of the editor, and the text's start.
pub fn too_big(text: &str) -> Option<(String, String)> {
    if text.len() <= MAX_EDIT {
        return None;
    }
    let size = match text.len() {
        n if n < 1 << 20 => format!("{} KB", n >> 10),
        n => format!("{:.1} MB", n as f64 / 1_048_576.0),
    };
    let start: String = text.chars().take(300).collect();
    let said = format!(
        "{size}: too big to edit here, laying it out would take more memory than \
         this machine may have. It's kept and sent as it is."
    );
    Some((said, format!("{}…", start.trim_end())))
}

/// Why `text` isn't JSON, if it isn't.
pub fn json_error(text: &str) -> Option<String> {
    (serde_json::from_str::<serde::de::IgnoredAny>(text).err()).map(|e| e.to_string())
}

/// What a file body sends: its size and Content-Type, or that the file isn't there. None
/// while there's no path, or one whose `{{variables}}` are still to fill in.
pub fn file_summary(path: &str) -> Option<Result<String, String>> {
    if path.trim().is_empty() || path.contains("{{") {
        return None;
    }
    Some(match std::fs::metadata(path) {
        Ok(m) if m.is_file() => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            Ok(format!("{} · {mime}", human_size(m.len() as usize)))
        }
        _ => Err(tf("File not found: {}", &[&path])),
    })
}
