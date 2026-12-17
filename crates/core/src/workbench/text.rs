//! How values read in a window: times, sizes, statuses, methods and what a capture carries.

use std::path::Path;

use crate::http;
use crate::i18n::{n_, t, tf};
use crate::model::Request;
use crate::store;

/// A folder's name as people read it, from its path; a request's only from before ids
/// (`App::name_of`).
pub fn leaf_name(path: &Path) -> String {
    let leaf = match store::is_request(path) {
        true => path.file_stem(),
        // A dot in a folder name is not an extension.
        false => path.file_name(),
    };
    store::unescape_name(&leaf.unwrap_or_default().to_string_lossy())
}

/// What Settings says under the System proxy, and whether it's a warning: `skipped` says
/// why the system's PAC script wasn't used; what Windows is configured with says nothing
/// about whether it worked.
pub fn system_proxy_note(skipped: Option<&str>) -> (String, bool) {
    if let Some(skipped) = skipped {
        return (skipped.to_owned(), true);
    }
    let note = match crate::net::system_auto_config() {
        (Some(url), _) => tf(
            "Windows is configured with a PAC script, which will be used:\n{}",
            &[&url],
        ),
        (None, true) => t(
            "Windows has \"Automatically detect settings\" on: the PAC script is \
             looked up via WPAD (DHCP, then DNS) before the first request. If \
             what it finds isn't a usable script, requests go out directly.",
        )
        .to_owned(),
        (None, false) => {
            t("Uses the OS proxy settings and HTTP(S)_PROXY / NO_PROXY variables.").to_owned()
        }
    };
    (note, false)
}

/// "Name (n)", or the name alone for none, as the request's tabs count their rows.
pub fn counted(n: usize, name: &str) -> String {
    match n {
        0 => name.to_owned(),
        n => format!("{name} ({n})"),
    }
}

/// `trust_ui`'s steps on `tab`: a line of text each, and the command it gives, naming `file`
/// as the shell it runs in reads it and the capture at `port`, or `lan` from another device.
pub fn trust_steps(
    tab: usize,
    file: &str,
    port: u16,
    lan: &str,
    windows: bool,
) -> Vec<(String, Option<String>)> {
    let say = |text: &str| (text.to_owned(), None);
    let run = |text: &str, code: String| (text.to_owned(), Some(code));
    let proxy = format!("http://127.0.0.1:{port}");
    match tab {
        0 => vec![
            run(
                t("For this user, in Safari, Chrome, Edge, apitool and most apps; macOS asks for your password:"),
                format!("security add-trusted-cert -r trustRoot -k ~/Library/Keychains/login.keychain-db \"{file}\""),
            ),
            say(t(
                "Or by hand: open the file in Keychain Access, double-click apitool capture CA, and under Trust set When using this certificate to Always Trust.",
            )),
            run(
                t("To take it back:"),
                "security delete-certificate -c \"apitool capture CA\" ~/Library/Keychains/login.keychain-db".into(),
            ),
            say(t(
                "Or by hand: in Keychain Access, under login › Certificates, delete apitool capture CA.",
            )),
        ],
        1 => vec![
            run(
                t("For this user, in Edge, Chrome, apitool and most apps, no administrator needed; Windows asks to confirm:"),
                format!("certutil -user -addstore Root \"{file}\""),
            ),
            say(t(
                "Or by hand: double-click the .crt file, Install Certificate…, Current User, then Place all certificates in the following store, Browse…, Trusted Root Certification Authorities. Left to pick the store, Windows puts it under Intermediate Certification Authorities, where it isn't trusted.",
            )),
            run(
                t("To take it back:"),
                "certutil -user -delstore Root \"apitool capture CA\"".into(),
            ),
            run(
                t("If it went under Intermediate Certification Authorities, from there too:"),
                "certutil -user -delstore CA \"apitool capture CA\"".into(),
            ),
            say(t(
                "Or by hand: run certmgr.msc, and under Trusted Root Certification Authorities › Certificates (and Intermediate Certification Authorities › Certificates) delete apitool capture CA.",
            )),
        ],
        2 => {
            // WSL reads a Windows path under /mnt, so the commands run there as they are.
            let file = wsl_path(file);
            vec![
                run(
                    t("Debian, Ubuntu, and Ubuntu in WSL:"),
                    format!("sudo cp \"{file}\" /usr/local/share/ca-certificates/apitool-capture-ca.crt && sudo update-ca-certificates"),
                ),
                run(
                    t("To take it back:"),
                    "sudo rm /usr/local/share/ca-certificates/apitool-capture-ca.crt && sudo update-ca-certificates --fresh".into(),
                ),
                run(t("Fedora, RHEL, Arch:"), format!("sudo trust anchor --store \"{file}\"")),
                run(t("To take it back:"), format!("sudo trust anchor --remove \"{file}\"")),
                run(
                    t("Chrome and Chromium keep their own list on Linux (certutil is in libnss3-tools):"),
                    format!("certutil -d sql:$HOME/.pki/nssdb -A -t \"C,,\" -n \"apitool capture CA\" -i \"{file}\""),
                ),
                run(
                    t("To take it back:"),
                    "certutil -d sql:$HOME/.pki/nssdb -D -n \"apitool capture CA\"".into(),
                ),
            ]
        }
        3 => vec![
            say(t(
                "Firefox keeps its own list: Settings › Privacy & Security › Certificates › View Certificates… › Authorities › Import…, pick the file and tick Trust this CA to identify websites.",
            )),
            run(
                t("On Windows and macOS it can use the system's instead: set this to true in about:config."),
                "security.enterprise_roots.enabled".into(),
            ),
            say(t(
                "To take it back: in the same Authorities list, pick apitool capture CA under apitool and Delete or Distrust…; set security.enterprise_roots.enabled back to false if you changed it.",
            )),
        ],
        4 => {
            let unset = match windows {
                true => "Remove-Item Env:HTTPS_PROXY, Env:HTTP_PROXY, Env:NODE_EXTRA_CA_CERTS, Env:REQUESTS_CA_BUNDLE, Env:SSL_CERT_FILE",
                false => "unset HTTPS_PROXY HTTP_PROXY NODE_EXTRA_CA_CERTS REQUESTS_CA_BUNDLE SSL_CERT_FILE",
            };
            let shell = match windows {
                true => format!(
                    "$env:HTTPS_PROXY = \"{proxy}\"; $env:HTTP_PROXY = \"{proxy}\"\n$env:NODE_EXTRA_CA_CERTS = \"{file}\"\n$env:REQUESTS_CA_BUNDLE = \"{file}\"; $env:SSL_CERT_FILE = \"{file}\""
                ),
                false => format!(
                    "export HTTPS_PROXY={proxy} HTTP_PROXY={proxy}\nexport NODE_EXTRA_CA_CERTS=\"{file}\"\nexport REQUESTS_CA_BUNDLE=\"{file}\" SSL_CERT_FILE=\"{file}\""
                ),
            };
            vec![
                run(
                    t("Many tools bring their own roots and don't read the system's proxy. In the shell to capture from:"),
                    shell,
                ),
                say(t(
                    "NODE_EXTRA_CA_CERTS adds to Node's roots. REQUESTS_CA_BUNDLE (Python requests, pip) and SSL_CERT_FILE (OpenSSL: Python, Ruby, PHP) replace theirs, which is fine while everything goes through the capture.",
                )),
                run(
                    t("To take them back in that shell (a new shell starts without them):"),
                    unset.into(),
                ),
                run("curl:", format!("curl --proxy {proxy} --cacert \"{file}\" https://example.com")),
                run(
                    t("Java, into the JDK's own list (its password is changeit):"),
                    format!("keytool -importcert -cacerts -alias apitool-capture -file \"{file}\""),
                ),
                run(
                    t("To take it back:"),
                    "keytool -delete -cacerts -alias apitool-capture".into(),
                ),
            ]
        }
        _ => vec![
            (
                tf(
                    "Tick Other devices too before Start, then set the phone's Wi-Fi proxy to Manual: server {}, port {}.",
                    &[&lan, &port],
                ),
                None,
            ),
            say(t("Get the file onto the phone: AirDrop, mail or a chat to yourself.")),
            say(t(
                "iPhone and iPad: open it, install it in Settings › Profile Downloaded, then turn it on in Settings › General › About › Certificate Trust Settings.",
            )),
            say(t(
                "Android: Settings › Security › Encryption & credentials › Install a certificate › CA certificate (names vary by maker). Chrome trusts it; since Android 7, other apps only if they opt in.",
            )),
            say(t(
                "To take it back: on iPhone and iPad, Settings › General › VPN & Device Management › apitool capture CA › Remove Profile; on Android, Settings › Security › Encryption & credentials › User credentials › apitool capture CA › Remove. Then set the Wi-Fi proxy back to Off.",
            )),
        ],
    }
}

/// A Windows path as WSL reads it, under /mnt; any other as it is.
pub fn wsl_path(path: &str) -> String {
    match path.as_bytes() {
        [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic() => {
            let rest = path[3..].replace('\\', "/");
            format!("/mnt/{}/{rest}", d.to_ascii_lowercase() as char)
        }
        _ => path.to_owned(),
    }
}

/// What a rule did to a flow, as its detail tells it.
pub fn applied_text(act: &crate::capture::Act) -> String {
    use crate::capture::Act;
    match act {
        Act::MapLocal(path) => tf("Map Local: answered from {}", &[path]),
        Act::MapRemote(url) => tf("Map Remote: sent to {}", &[url]),
        Act::RequestHeader(name, value) if value.is_empty() => {
            tf("Request header {} removed", &[name])
        }
        Act::RequestHeader(name, value) => tf("Request header set: {}: {}", &[name, value]),
        Act::ResponseHeader(name, value) if value.is_empty() => {
            tf("Response header {} removed", &[name])
        }
        Act::ResponseHeader(name, value) => tf("Response header set: {}: {}", &[name, value]),
        Act::Throttle {
            delay_ms,
            kib_per_s: 0,
        } => tf("Throttled: held {} ms", &[delay_ms]),
        Act::Throttle {
            delay_ms,
            kib_per_s,
        } => tf(
            "Throttled: held {} ms, at most {} KiB/s",
            &[delay_ms, kib_per_s],
        ),
        Act::Breakpoint { .. } => t("Held at a breakpoint").into(),
    }
}

/// What a flow is listed as: a tunnel that carries MQTT as MQTT.
pub fn flow_method(f: &crate::capture::Flow) -> &str {
    match f.mqtt {
        Some(_) => "MQTT",
        None => &f.method,
    }
}

/// How the capture shows bytes: Auto by what they are, or as picked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BytesView {
    Auto,
    Text,
    Hex,
    Base64,
}

/// A flow as it went: the request, then the answer, each with its headers, the start of
/// its body and its trailers; a WebSocket's messages after its 101, an MQTT tunnel's
/// packets.
pub fn flow_text(f: &crate::capture::Flow, view: BytesView) -> String {
    use std::fmt::Write;
    // A body this long is a download, not something to read here; Copy has the same.
    pub const SHOWN: usize = 64 * 1024;
    // Laid out again with each message that comes: the newest, each to a few lines.
    pub const SHOWN_MESSAGES: usize = 200;
    pub const MESSAGE_SHOWN: usize = 4 * 1024;
    let message = |out: &mut String, m: &crate::capture::Message| {
        for (name, value) in &m.headers {
            let _ = writeln!(out, "{name}: {value}");
        }
        if !m.body.is_empty() {
            out.push('\n');
            let header = |name: &str| {
                (m.headers.iter())
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map_or("", |(_, v)| v.as_str())
            };
            let (kind, coding) = (header("content-type"), header("grpc-encoding"));
            bytes_text(out, &m.content(), kind, coding, view, SHOWN);
            if m.cut() {
                let (kept, all) = (human_size(m.body.len()), human_size(m.size as usize));
                let _ = writeln!(out, "{}", tf("(the first {} of {})", &[&kept, &all]));
            }
        }
        if !m.trailers.is_empty() {
            let _ = writeln!(out, "\n{}", t("Trailers"));
            for (name, value) in &m.trailers {
                let _ = writeln!(out, "{name}: {value}");
            }
        }
    };
    let mut out = format!("{} {}\n", f.method, f.url);
    for act in &f.applied {
        let _ = writeln!(out, "# {}", applied_text(act));
    }
    message(&mut out, &f.request);
    if let Some(status) = f.status {
        let _ = writeln!(out, "\n{status}");
        message(&mut out, &f.response);
    }
    let ws = f.status == Some(101);
    if ws || f.mqtt.is_some() {
        out.push('\n');
        if let Some(level) = f.mqtt {
            let _ = writeln!(out, "{}", crate::capture::mqtt::version(level));
        }
        let skipped = f.messages.len().saturating_sub(SHOWN_MESSAGES);
        let earlier = f.dropped + skipped as u64;
        if earlier > 0 {
            let _ = writeln!(
                out,
                "{}",
                tf("({} earlier messages not shown)", &[&earlier])
            );
        }
        for m in &f.messages[skipped..] {
            let (arrow, at) = (if m.sent { "↑" } else { "↓" }, clock(m.at, *UTC_OFFSET));
            if let Some(p) = &m.mqtt {
                let _ = write!(out, "{arrow} {at} {}", p.name());
                if p.kind == crate::capture::mqtt::PUBLISH {
                    let _ = write!(out, " {}", human_size(m.size as usize));
                }
                if !p.summary.is_empty() {
                    let _ = write!(out, "  {}", p.summary);
                }
                out.push('\n');
                for (name, value) in &p.fields {
                    let _ = writeln!(out, "  {name}: {value}");
                }
                if !m.data.is_empty() {
                    // MQTT 5 can say what its message is: shown as an HTTP body of that
                    // type would be, UTF-8 as text.
                    let field = |name: &str| {
                        (p.fields.iter())
                            .find(|(k, _)| k == name)
                            .map(|(_, v)| v.as_str())
                    };
                    let kind = match (field("Content Type"), field("Payload Format Indicator")) {
                        (Some(kind), _) => kind,
                        (None, Some("UTF-8")) => "text/plain",
                        _ => "",
                    };
                    bytes_text(&mut out, &m.data, kind, "", view, MESSAGE_SHOWN);
                }
                continue;
            }
            let kind = match m.opcode {
                0 => "continuation",
                1 => "text",
                2 => "binary",
                8 => "close",
                9 => "ping",
                10 => "pong",
                _ => "?",
            };
            let _ = write!(out, "{arrow} {at} {kind} {}", human_size(m.size as usize));
            match m.close() {
                Some(close) => _ = writeln!(out, "  {}", close_text(close)),
                None if m.data.is_empty() => out.push('\n'),
                None => {
                    out.push('\n');
                    // A text message is UTF-8 by the protocol, control characters and all
                    // (SignalR ends each with 0x1e).
                    let kind = if m.opcode == 1 { "text/plain" } else { "" };
                    bytes_text(&mut out, &m.data, kind, "", view, MESSAGE_SHOWN);
                }
            }
        }
        // Who ended it and why: the first Close, else none came.
        match f
            .close()
            .and_then(|c| Some((c.sent, c.close()?)))
            .filter(|_| ws)
        {
            Some((true, close)) => {
                let _ = writeln!(
                    out,
                    "\n{}",
                    tf("Closed by the app: {}", &[&close_text(close)])
                );
            }
            Some((false, close)) => {
                let _ = writeln!(
                    out,
                    "\n{}",
                    tf("Closed by the server: {}", &[&close_text(close)])
                );
            }
            None if ws && f.elapsed.is_some() => {
                let ended = close_text((1006, String::new()));
                let _ = writeln!(out, "\n{ended}");
            }
            None => {}
        }
    }
    // Counted as the bytes go, so while it's open too.
    if f.tunnel() || ws {
        let (sent, received) = (
            human_size(f.request.size as usize),
            human_size(f.response.size as usize),
        );
        let _ = writeln!(out, "\n{}", tf("{} sent, {} received", &[&sent, &received]));
    }
    if let Some(ended) = &f.ended {
        let _ = writeln!(out, "\n{}", tf("Ended: {}", &[ended]));
    }
    if let Some(e) = &f.error {
        let _ = writeln!(out, "\n{e}");
    }
    out
}

/// A Close's code, what it means, and its reason.
pub fn close_text((code, reason): (u16, String)) -> String {
    let meaning = match code {
        1000 => n_("normal closure"),
        1001 => n_("going away"),
        1002 => n_("protocol error"),
        1003 => n_("unsupported data"),
        1005 => n_("no code given"),
        1006 => n_("ended without a Close"),
        1007 => n_("invalid data"),
        1008 => n_("policy violation"),
        1009 => n_("message too big"),
        1010 => n_("an extension is missing"),
        1011 => n_("server error"),
        1012 => n_("service restart"),
        1013 => n_("try again later"),
        1014 => n_("bad gateway"),
        1015 => n_("TLS handshake failed"),
        3000..=3999 => n_("a library's or framework's own"),
        4000..=4999 => n_("the app's own"),
        _ => "",
    };
    let mut text = format!("{code} {}", t(meaning));
    if !reason.is_empty() {
        text = format!("{} — {reason}", text.trim_end());
    }
    text
}

/// `bytes` as `view` shows them, about `max` of them, a line end after. Auto: a gRPC body
/// as its messages, protobuf without its schema, text as it is, anything else as a hex
/// dump.
pub fn bytes_text(
    out: &mut String,
    bytes: &[u8],
    kind: &str,
    coding: &str,
    view: BytesView,
    max: usize,
) {
    use crate::binary;
    use base64::Engine;
    use std::fmt::Write;
    let kind = kind.to_ascii_lowercase();
    // 16 bytes make a line of 78 characters.
    let cap = match view {
        BytesView::Hex => max / 4,
        _ => max,
    };
    let shown = &bytes[..bytes.len().min(cap)];
    let text = match view {
        BytesView::Text => binary::lossy(shown),
        BytesView::Hex => binary::hexdump(shown),
        BytesView::Base64 => base64::engine::general_purpose::STANDARD.encode(shown),
        BytesView::Auto if kind.starts_with("application/grpc") => {
            if let Some(list) = binary::grpc_messages(bytes, coding) {
                for (i, g) in list.iter().enumerate() {
                    let (n, size) = (i + 1, human_size(g.size));
                    let title = match (g.trailers, g.compressed) {
                        (true, _) => t("gRPC-Web trailers").to_owned(),
                        (false, true) => tf("gRPC message {}, {}, compressed", &[&n, &size]),
                        (false, false) => tf("gRPC message {}, {}", &[&n, &size]),
                    };
                    let _ = writeln!(out, "{title}");
                    let data = &g.data;
                    let json = kind.contains("json");
                    let text = match (g.trailers || json, binary::protobuf(data)) {
                        (true, _) | (false, None) => auto_text(&data[..data.len().min(max)], true),
                        (false, Some(fields)) => fields,
                    };
                    out.push_str(text.trim_end_matches('\n'));
                    out.push('\n');
                }
                return;
            }
            auto_text(shown, false)
        }
        BytesView::Auto if kind.contains("protobuf") => match binary::protobuf(bytes) {
            Some(fields) => fields,
            None => auto_text(shown, false),
        },
        BytesView::Auto => {
            let texty = ["text/", "json", "xml", "javascript"]
                .iter()
                .any(|k| kind.contains(k));
            auto_text(shown, texty)
        }
    };
    out.push_str(text.trim_end_matches('\n'));
    out.push('\n');
    if bytes.len() > shown.len() {
        let (shown, all) = (human_size(shown.len()), human_size(bytes.len()));
        let _ = writeln!(out, "{}", tf("({} of {} shown)", &[&shown, &all]));
    }
}

/// Text as it is, `texty` text with its control characters too; else a hex dump.
pub fn auto_text(bytes: &[u8], texty: bool) -> String {
    use crate::binary;
    match binary::printable(bytes) {
        Some(text) => text.to_owned(),
        None if texty && binary::utf8(bytes).is_some() => binary::lossy(bytes),
        None => binary::hexdump(&bytes[..bytes.len().min(4096)]),
    }
}

/// What a captured exchange becomes as a request: as importing its HAR would make it,
/// the answer saved as its example.
pub fn captured_request(f: &crate::capture::Flow) -> Option<(String, Request)> {
    let har = crate::capture::har(&[f]);
    let crate::postman::Import::Collection { requests, .. } = crate::har::import(&har) else {
        return None;
    };
    let (key, request) = requests.into_iter().next()?;
    let name = key.rsplit('/').next().unwrap_or(&key);
    Some((store::unescape_name(name), request))
}

/// A stream event shown whole: pretty when it's JSON, also after the `[topic]` or event
/// name it starts with, which kept MQTT's and Socket.IO's as one long line.
pub fn pretty_event(text: &str) -> String {
    if let Some(pretty) = http::pretty_json(text) {
        return pretty;
    }
    // An object or array: `chat 5` stays on its line.
    let split = (text.split_once(' ')).filter(|(_, rest)| rest.starts_with(['{', '[']));
    let pretty =
        split.and_then(|(head, rest)| Some(format!("{head}\n{}", http::pretty_json(rest)?)));
    pretty.unwrap_or_else(|| text.to_owned())
}

/// A send's failure in one line, as Postman's "Could not send request" says it. Of a chain
/// (`http::error_chain`) the innermost cause, the one that says what to fix; a script's
/// failure whole, as its last line alone ("Request failed: not a function") hid that
/// nothing was sent, and why.
pub fn failure_line(e: &str) -> String {
    let last = e.lines().last().unwrap_or_default().trim();
    match last.strip_prefix("caused by: ") {
        Some(why) => tf("Request failed: {}", &[&why]),
        None if e.contains('\n') => e.lines().map(str::trim).collect::<Vec<_>>().join(" "),
        None => tf("Request failed: {}", &[&last]),
    }
}

pub fn method_name(m: &str) -> &str {
    match m {
        "WS" => "WebSocket",
        "SOCKETIO" => "Socket.IO",
        "GRAPHQL" => "GraphQL",
        // As its project writes it.
        "NATS" => "NATS",
        "GRPC" => "gRPC",
        m => m,
    }
}

pub fn short_method(m: &str) -> &str {
    match m {
        "DELETE" => "DEL",
        "OPTIONS" => "OPT",
        "CONNECT" => "CONN",
        m => m,
    }
}

/// "5 min ago": local wall-clock time would need time zone data.
pub fn ago(unix_secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match now.saturating_sub(unix_secs) {
        s if s < 60 => t("just now").into(),
        s if s < 3600 => tf("{} min ago", &[&(s / 60)]),
        s if s < 86400 => tf("{} h ago", &[&(s / 3600)]),
        s => tf("{} d ago", &[&(s / 86400)]),
    }
}

/// Seconds east of UTC here. The standard library has no time zones; SQLite's localtime
/// asks the OS, on every platform. ponytail: read once, so a DST change mid-session is an
/// hour off until restart.
pub static UTC_OFFSET: std::sync::LazyLock<i64> = std::sync::LazyLock::new(|| {
    let sql = "SELECT strftime('%s', 'now', 'localtime') - strftime('%s', 'now')";
    (rusqlite::Connection::open_in_memory())
        .and_then(|db| db.query_row(sql, [], |r| r.get(0)))
        .unwrap_or(0)
});

/// `at` as a time of day `offset` seconds east of UTC: "14:03:07.250".
pub fn clock(at: std::time::SystemTime, offset: i64) -> String {
    let ms = (at.duration_since(std::time::UNIX_EPOCH)).map_or(0, |d| d.as_millis() as i64);
    let day = (ms + offset * 1000).rem_euclid(86_400_000);
    let (h, m, s) = (day / 3_600_000, day / 60_000 % 60, day / 1000 % 60);
    format!("{h:02}:{m:02}:{s:02}.{:03}", day % 1000)
}

/// What a status code means, for the hover on it, as Postman shows.
pub fn status_meaning(status: u16) -> &'static str {
    match status {
        200 => n_("OK: the request succeeded."),
        201 => n_("Created: the request succeeded and a new resource was created."),
        202 => n_("Accepted: received, but not acted on yet."),
        204 => n_("No Content: succeeded, with no body to return."),
        206 => n_("Partial Content: only the requested range is returned."),
        301 => n_("Moved Permanently: the resource has a new URL for good."),
        302 => n_("Found: the resource is at another URL for now."),
        303 => n_("See Other: get the result from another URL with GET."),
        304 => n_("Not Modified: the cached copy is still good."),
        307 => n_("Temporary Redirect: repeat the same request at another URL."),
        308 => n_("Permanent Redirect: repeat the same request at another URL, from now on."),
        400 => n_(
            "Bad Request: the server can't process the request as sent (syntax, framing, values).",
        ),
        401 => n_("Unauthorized: credentials are missing or wrong."),
        403 => n_("Forbidden: the credentials are known but not allowed to do this."),
        404 => n_("Not Found: nothing at this URL."),
        405 => n_("Method Not Allowed: the URL exists but not for this method."),
        406 => n_("Not Acceptable: nothing matches the Accept headers."),
        408 => n_("Request Timeout: the server gave up waiting for the request."),
        409 => n_("Conflict: the request clashes with the resource's current state."),
        410 => n_("Gone: the resource was here and was removed for good."),
        413 => n_("Content Too Large: the body is bigger than the server accepts."),
        415 => n_("Unsupported Media Type: the server doesn't take this Content-Type."),
        422 => n_("Unprocessable Content: well-formed, but the values don't pass validation."),
        429 => n_("Too Many Requests: rate limited; see Retry-After."),
        500 => n_("Internal Server Error: the server failed while handling the request."),
        501 => n_("Not Implemented: the server doesn't support this method."),
        502 => n_("Bad Gateway: a proxy or gateway got a bad answer from upstream."),
        503 => n_("Service Unavailable: overloaded or down for maintenance; see Retry-After."),
        504 => n_("Gateway Timeout: a proxy or gateway got no answer from upstream in time."),
        _ => match status / 100 {
            1 => n_("Informational: the request was received and goes on."),
            2 => n_("Success: the request was received, understood and accepted."),
            3 => n_("Redirection: more action is needed to complete the request."),
            4 => n_("Client error: the request is wrong or can't be fulfilled."),
            _ => n_("Server error: the server failed to fulfil a valid request."),
        },
    }
}

pub fn human_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", mb(bytes)),
    }
}

pub fn mb(bytes: usize) -> f64 {
    bytes as f64 / 1_048_576.0
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Stream log times are times of day where the user is, as the server's logs have them.
    #[test]
    fn log_times_are_times_of_day_where_the_user_is() {
        let ms = ((14 * 60 + 3) * 60 + 7) * 1000 + 250;
        let at = std::time::UNIX_EPOCH + Duration::from_millis(ms);
        assert_eq!(clock(at, 0), "14:03:07.250");
        assert_eq!(clock(at, 8 * 3600), "22:03:07.250");
        assert_eq!(clock(at, -15 * 3600), "23:03:07.250", "the day before");
        // The OS's own zone, through SQLite: what `date` says.
        #[cfg(unix)]
        {
            let out = std::process::Command::new("date")
                .arg("+%z")
                .output()
                .unwrap();
            let z = String::from_utf8(out.stdout).unwrap();
            let (sign, hm) = z.trim().split_at(1);
            let (h, m): (i64, i64) = (hm[..2].parse().unwrap(), hm[2..].parse().unwrap());
            let secs = (h * 3600 + m * 60) * if sign == "-" { -1 } else { 1 };
            assert_eq!(*UTC_OFFSET, secs);
        }
    }

    /// MQTT's `[topic]` and Socket.IO's event name kept their JSON on one long line.
    #[test]
    fn a_stream_event_is_pretty_after_its_topic_or_name() {
        assert_eq!(pretty_event(r#"[a/1] {"x":1}"#), "[a/1]\n{\n  \"x\": 1\n}");
        assert_eq!(pretty_event("chat [1,2]"), "chat\n[\n  1,\n  2\n]");
        assert_eq!(pretty_event(r#"{"x":1}"#), "{\n  \"x\": 1\n}");
        for plain in ["chat 5", "echo hello", "[a/1] {not json"] {
            assert_eq!(pretty_event(plain), plain);
        }
    }

    /// What the VDI showed: a gRPC body read as text with its NULs (a blank line, cut at the
    /// first NUL when copied) or as "319 B of binary data", and no call status. Now each
    /// message's fields and the status from the trailers; a WebSocket's messages each way
    /// and who closed it with what code. No view puts a NUL in the text.
    #[test]
    fn captured_grpc_and_websockets_read_as_what_they_carry() {
        use crate::capture::{CLOSE, Flow, Message, StreamMessage};
        let pairs = |p: &[(&str, &str)]| -> Vec<(String, String)> {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let message = |headers: &[(&str, &str)], body: &[u8], trailers: &[(&str, &str)]| Message {
            headers: pairs(headers),
            body: body.to_vec(),
            size: body.len() as u64,
            trailers: pairs(trailers),
        };
        let flow = |method: &str, url: &str, request, status, response| Flow {
            id: 1,
            at: std::time::SystemTime::now(),
            method: method.into(),
            url: url.into(),
            request,
            status,
            response,
            elapsed: Some(Duration::from_millis(5)),
            error: None,
            applied: Vec::new(),
            messages: Vec::new(),
            dropped: 0,
            ended: None,
            mqtt: None,
        };
        let grpc = [("content-type", "application/grpc")];
        let call = flow(
            "POST",
            "http://grpcb.in:9000/grpc.reflection.v1.ServerReflection/ServerReflectionInfo",
            message(&grpc, &[0, 0, 0, 0, 2, 0x3a, 0], &[]),
            Some(200),
            message(
                &grpc,
                &[0, 0, 0, 0, 3, 0x08, 0x96, 0x01],
                &[("grpc-status", "0")],
            ),
        );
        let text = flow_text(&call, BytesView::Auto);
        assert!(text.contains("\ngRPC message 1, 2 B\n7: \"\"\n"), "{text}");
        assert!(text.contains("\ngRPC message 1, 3 B\n1: 150\n"), "{text}");
        assert!(text.ends_with("\nTrailers\ngrpc-status: 0\n"), "{text}");
        for view in [
            BytesView::Auto,
            BytesView::Text,
            BytesView::Hex,
            BytesView::Base64,
        ] {
            assert!(!flow_text(&call, view).contains('\0'), "{view:?}");
        }
        assert!(flow_text(&call, BytesView::Hex).contains("00 00 00 00 02 3a 00"));
        assert!(flow_text(&call, BytesView::Base64).contains("\nAAAAAAI6AA==\n"));

        let ws_message = |sent: bool, opcode: u8, data: &[u8]| StreamMessage {
            at: std::time::SystemTime::now(),
            sent,
            opcode,
            data: data.to_vec(),
            size: data.len() as u64,
            mqtt: None,
        };
        let mut ws = flow(
            "GET",
            "https://sports-api.polymarket.com/ws",
            message(&[("upgrade", "websocket")], b"", &[]),
            Some(101),
            message(&[("upgrade", "websocket")], b"", &[]),
        );
        let bye = [&1000u16.to_be_bytes()[..], b"bye"].concat();
        ws.messages = vec![
            ws_message(true, 1, b"{\"subscribe\":\"nba\"}"),
            ws_message(false, 1, b"{\"score\":\"101-99\"}\x1e"),
            ws_message(false, 2, &[0, 1, 2]),
            ws_message(true, CLOSE, &bye),
            ws_message(false, CLOSE, &bye),
        ];
        (ws.request.size, ws.response.size) = (40, 48);
        let text = flow_text(&ws, BytesView::Auto);
        let lines: Vec<_> = text.lines().collect();
        let at = |prefix: &str, kind: &str| {
            let i = lines
                .iter()
                .position(|l| l.starts_with(prefix) && l.contains(kind));
            i.unwrap_or_else(|| panic!("no {prefix} {kind}: {text}"))
        };
        assert_eq!(lines[at("↑", "text") + 1], "{\"subscribe\":\"nba\"}");
        assert_eq!(lines[at("↓", "text") + 1], "{\"score\":\"101-99\"}\u{fffd}");
        assert!(
            lines[at("↓", "binary") + 1].starts_with("00000000  00 01 02 "),
            "{text}"
        );
        assert!(lines[at("↑", "close")].ends_with("close 5 B  1000 normal closure — bye"));
        assert!(
            text.contains("\nClosed by the app: 1000 normal closure — bye\n"),
            "{text}"
        );
        assert!(text.contains("\n40 B sent, 48 B received\n"), "{text}");

        ws.messages.truncate(3);
        let text = flow_text(&ws, BytesView::Auto);
        assert!(text.contains("\n1006 ended without a Close\n"), "{text}");
        let mut tunnel = flow(
            "CONNECT",
            "broker.emqx.io:1883",
            message(&[], b"", &[]),
            Some(200),
            message(&[], b"", &[]),
        );
        tunnel.ended = Some("connection aborted (os error 10053)".into());
        let text = flow_text(&tunnel, BytesView::Auto);
        assert!(
            text.ends_with("\nEnded: connection aborted (os error 10053)\n"),
            "{text}"
        );

        // An MQTT tunnel lists as MQTT and reads as its packets: each one's header, a
        // CONNECT's login, a PUBLISH's message; no WebSocket Close is looked for.
        assert_eq!(flow_method(&tunnel), "CONNECT");
        let packet = |sent: bool, kind: u8, summary: &str, fields: &[(&str, &str)], data: &[u8]| {
            StreamMessage {
                mqtt: Some(crate::capture::mqtt::Packet {
                    kind,
                    summary: summary.into(),
                    fields: pairs(fields),
                }),
                opcode: 2,
                ..ws_message(sent, 2, data)
            }
        };
        tunnel.mqtt = Some(4);
        tunnel.messages = vec![
            packet(
                true,
                1,
                "tester · keep alive 60 s",
                &[("username", "u")],
                b"",
            ),
            packet(false, 3, "a/1 · QoS 0", &[], b"{\"t\":21}"),
        ];
        assert_eq!(flow_method(&tunnel), "MQTT");
        let text = flow_text(&tunnel, BytesView::Auto);
        let lines: Vec<_> = text.lines().collect();
        let i = lines.iter().position(|l| *l == "MQTT 3.1.1").expect(&text);
        assert!(lines[i + 1].starts_with("↑ "), "{text}");
        assert!(
            lines[i + 1].ends_with(" CONNECT  tester · keep alive 60 s"),
            "{text}"
        );
        assert_eq!(lines[i + 2], "  username: u");
        assert!(
            lines[i + 3].ends_with(" PUBLISH 8 B  a/1 · QoS 0"),
            "{text}"
        );
        assert_eq!(lines[i + 4], "{\"t\":21}");
        assert!(!text.contains("1006"), "{text}");

        // MQTT 5 saying its message is UTF-8 shows it as text, control characters and all,
        // where bytes unlabelled read as binary.
        let ticks = b"21\x1e22\x1e";
        tunnel.messages = vec![
            packet(
                false,
                3,
                "t · QoS 0",
                &[("Payload Format Indicator", "UTF-8")],
                ticks,
            ),
            packet(false, 3, "t · QoS 0", &[], ticks),
        ];
        let text = flow_text(&tunnel, BytesView::Auto);
        let lines: Vec<_> = text.lines().collect();
        let i = lines
            .iter()
            .position(|l| l.ends_with("  t · QoS 0"))
            .expect(&text);
        assert_eq!(lines[i + 2], "21\u{fffd}22\u{fffd}");
        assert!(lines[i + 4].starts_with("00000000  32 31 1e "), "{text}");
    }

    /// Every command the guide gives is pasted as is, so it names the exported file as its
    /// shell reads it: quoted for a space, a Windows path under /mnt for WSL's Linux, and
    /// PowerShell's syntax on Windows; tools and phones are pointed at the capture's port.
    #[test]
    fn the_trust_commands_name_the_file_as_their_shell_reads_it() {
        let file = r"C:\Users\Jo Lee\apitool-capture-ca.crt";
        let codes = |tab, file, windows| -> Vec<String> {
            (trust_steps(tab, file, 9091, "192.168.1.5", windows).into_iter())
                .filter_map(|(_, code)| code)
                .collect()
        };
        assert_eq!(
            codes(0, "/Users/jo/ca.crt", false)[0],
            r#"security add-trusted-cert -r trustRoot -k ~/Library/Keychains/login.keychain-db "/Users/jo/ca.crt""#
        );
        assert_eq!(
            codes(1, file, true)[0],
            r#"certutil -user -addstore Root "C:\Users\Jo Lee\apitool-capture-ca.crt""#
        );
        let linux = codes(2, file, true);
        // Each way in, then its way out.
        assert_eq!(linux.len(), 6);
        for code in linux.iter().step_by(2) {
            assert!(
                code.contains("\"/mnt/c/Users/Jo Lee/apitool-capture-ca.crt\""),
                "{code}"
            );
        }
        assert_eq!(wsl_path("/home/jo/ca.crt"), "/home/jo/ca.crt");
        let shell = &codes(4, file, true)[0];
        assert!(
            shell.contains(r#"$env:HTTPS_PROXY = "http://127.0.0.1:9091""#),
            "{shell}"
        );
        assert!(
            shell.contains(&format!("$env:NODE_EXTRA_CA_CERTS = \"{file}\"")),
            "{shell}"
        );
        let shell = &codes(4, "/Users/jo/ca.crt", false)[0];
        assert!(
            shell.contains("export HTTPS_PROXY=http://127.0.0.1:9091"),
            "{shell}"
        );
        assert!(
            shell.contains(r#"export NODE_EXTRA_CA_CERTS="/Users/jo/ca.crt""#),
            "{shell}"
        );
        let phone = &trust_steps(5, file, 9091, "192.168.1.5", false)[0].0;
        assert!(phone.contains("server 192.168.1.5, port 9091"), "{phone}");
    }
}
