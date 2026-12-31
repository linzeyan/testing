//! The capture proxy, as Proxyman and Charles have: what apps send through it is forwarded
//! with the app's own network settings and kept as flows. HTTPS passes as a tunnel, seen
//! only as its host and byte counts, unless decrypting: then its TLS ends here, with a
//! certificate for its host from apitool's CA, and its requests are flows as any other.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, BodyStream, Full, StreamBody};
use hyper::body::{Body as _, Frame, Incoming};
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::http::error_chain;
use crate::model::HttpVersion;
use crate::net::{Clients, Route};

pub mod mqtt;

/// Past these the oldest flows go and a body is cut: the VDI has little RAM to spare.
pub const MAX_FLOWS: usize = 1000;
pub const MAX_BODY: usize = 256 * 1024;

/// Added to what the proxy forwards; seeing it come back means the proxy is its own
/// upstream, which would loop until something ran out.
const VIA: &str = "1.1 apitool-capture";

/// Headers about one hop, not the request: the proxy's own connection to each side has its
/// own. Host comes from the URL.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

#[derive(Clone, Debug, Default)]
pub struct Message {
    pub headers: Vec<(String, String)>,
    /// The first `MAX_BODY` bytes.
    pub body: Vec<u8>,
    /// All of it, as it went through.
    pub size: u64,
    /// What came after the body: a gRPC call's status is here, not in the headers.
    pub trailers: Vec<(String, String)>,
}

impl Message {
    fn take(&mut self, chunk: &[u8]) {
        let room = MAX_BODY.saturating_sub(self.body.len());
        self.body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        self.size += chunk.len() as u64;
    }

    /// Only the first `MAX_BODY` bytes were kept.
    pub fn cut(&self) -> bool {
        self.size > self.body.len() as u64
    }

    /// The body unpacked from its Content-Encoding, as devtools show it: apps ask for gzip
    /// or br, and the bytes as they went read as binary. A cut body gives what its start
    /// unpacks to; one that doesn't unpack stays as it went.
    pub fn content(&self) -> Cow<'_, [u8]> {
        use std::io::Read;
        let coding = (self.headers.iter())
            .find(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, v)| v.trim().to_ascii_lowercase());
        let body = self.body.as_slice();
        let unpack = |mut r: Box<dyn Read + '_>| {
            let (mut out, mut chunk) = (Vec::new(), [0u8; 16 * 1024]);
            // Up to an error too: a cut body ends mid-stream. Capped, as a few KiB can
            // unpack to gigabytes.
            while out.len() < MAX_UNPACKED {
                match r.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                }
            }
            out
        };
        let out = match coding.as_deref() {
            Some("gzip" | "x-gzip") => unpack(Box::new(flate2::read::MultiGzDecoder::new(body))),
            // zlib-wrapped as the RFC says; some servers send it raw.
            Some("deflate") => match unpack(Box::new(flate2::read::ZlibDecoder::new(body))) {
                out if out.is_empty() => unpack(Box::new(flate2::read::DeflateDecoder::new(body))),
                out => out,
            },
            Some("br") => unpack(Box::new(brotli_decompressor::Decompressor::new(body, 4096))),
            _ => return Cow::Borrowed(body),
        };
        match out.is_empty() {
            true => Cow::Borrowed(body),
            false => Cow::Owned(out),
        }
    }
}

/// What `Message::content` unpacks at most.
const MAX_UNPACKED: usize = 4 * MAX_BODY;

#[derive(Clone, Debug)]
pub struct Flow {
    pub id: u64,
    pub at: SystemTime,
    pub method: String,
    /// Absolute; a tunnel's is its `host:port`.
    pub url: String,
    pub request: Message,
    /// None until it answers, and for what never does.
    pub status: Option<u16>,
    pub response: Message,
    /// None while it goes on.
    pub elapsed: Option<Duration>,
    pub error: Option<String>,
    /// The rules that changed it, a Map Remote's as the URL it went to.
    pub applied: Vec<Act>,
    /// A WebSocket's messages both ways once it switched, or an MQTT connection's packets,
    /// oldest first: the latest `MAX_MESSAGES`, `MAX_MESSAGE_BYTES` of them at most.
    pub messages: Vec<StreamMessage>,
    /// How many older messages went to keep to those caps.
    pub dropped: u64,
    /// How a tunnel that worked ended, when not cleanly: a reset once bytes went both ways
    /// is how many apps hang up, so it's told, not an error (see `pipe`).
    pub ended: Option<String>,
    /// The MQTT level its app's CONNECT said, for a tunnel that carries MQTT.
    pub mqtt: Option<u8>,
}

impl Flow {
    pub fn tunnel(&self) -> bool {
        self.method == "CONNECT"
    }

    /// The first Close, which says who ended a WebSocket and why.
    pub fn close(&self) -> Option<&StreamMessage> {
        self.messages.iter().find(|m| m.opcode == CLOSE)
    }

    fn keep(&mut self, got: Vec<StreamMessage>) {
        if got.is_empty() {
            return;
        }
        self.messages.extend(got);
        let mut gone = self.messages.len().saturating_sub(MAX_MESSAGES);
        let mut kept: usize = self.messages[gone..].iter().map(|m| m.data.len()).sum();
        // The newest always stays: a Close comes last.
        while kept > MAX_MESSAGE_BYTES && gone + 1 < self.messages.len() {
            kept -= self.messages[gone].data.len();
            gone += 1;
        }
        self.messages.drain(..gone);
        self.dropped += gone as u64;
    }
}

/// A WebSocket kept open for hours mustn't fill the memory: the newest messages stay.
pub const MAX_MESSAGES: usize = 1000;
const MAX_MESSAGE_BYTES: usize = 4 * MAX_BODY;

pub const CLOSE: u8 = 8;

/// One WebSocket message as it went, its frames joined, or one MQTT packet.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamMessage {
    pub at: SystemTime,
    /// The app's to the server; else the server's to the app.
    pub sent: bool,
    /// 1 text, 2 binary, 8 close, 9 ping, 10 pong; 0 a continuation whose start was missed.
    pub opcode: u8,
    /// Unmasked and, compressed (permessage-deflate), unpacked: the first `MAX_BODY` bytes.
    pub data: Vec<u8>,
    /// Its payload as it went, all of it.
    pub size: u64,
    /// An MQTT packet's type and header; `data` is its message.
    pub mqtt: Option<mqtt::Packet>,
}

impl StreamMessage {
    /// A Close's code and reason; 1005 when it gave none, as RFC 6455 has it.
    pub fn close(&self) -> Option<(u16, String)> {
        (self.opcode == CLOSE).then(|| match self.data.get(..2) {
            Some(&[a, b]) => {
                let reason = String::from_utf8_lossy(&self.data[2..]).into_owned();
                (u16::from_be_bytes([a, b]), reason)
            }
            _ => (1005, String::new()),
        })
    }
}

/// The flows so far, oldest first, and how the window is told to redraw.
#[derive(Clone)]
pub struct Flows {
    list: Arc<Mutex<Vec<Flow>>>,
    changed: Arc<dyn Fn() + Send + Sync>,
}

impl Flows {
    pub fn new(changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            list: Default::default(),
            changed: Arc::new(changed),
        }
    }

    /// Read under the lock: a copy each frame would be every kept body.
    pub fn with<R>(&self, f: impl FnOnce(&[Flow]) -> R) -> R {
        f(&self.list.lock().unwrap())
    }

    pub fn clear(&self) {
        self.list.lock().unwrap().clear();
    }

    fn start(&self, method: &str, url: &str, headers: &HeaderMap) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut list = self.list.lock().unwrap();
        if list.len() >= MAX_FLOWS {
            let over = list.len() + 1 - MAX_FLOWS;
            list.drain(..over);
        }
        list.push(Flow {
            id,
            at: SystemTime::now(),
            method: method.to_owned(),
            url: url.to_owned(),
            request: Message {
                headers: pairs(headers),
                ..Default::default()
            },
            status: None,
            response: Message::default(),
            elapsed: None,
            error: None,
            applied: Vec::new(),
            messages: Vec::new(),
            dropped: 0,
            ended: None,
            mqtt: None,
        });
        drop(list);
        (self.changed)();
        id
    }

    /// Gone already when cleared meanwhile.
    fn update(&self, id: u64, f: impl FnOnce(&mut Flow)) {
        let mut list = self.list.lock().unwrap();
        // Still going on: near the end.
        if let Some(flow) = list.iter_mut().rev().find(|flow| flow.id == id) {
            let failed = flow.error.is_some();
            f(flow);
            // Into the log too, which is what a user sends when an app can't connect.
            if let (false, Some(e)) = (failed, &flow.error) {
                log::debug!("capture: {} {}: {e}", flow.method, flow.url);
            }
        }
        drop(list);
        (self.changed)();
    }
}

fn pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    let text = |v: &HeaderValue| String::from_utf8_lossy(v.as_bytes()).into_owned();
    (headers.iter())
        .map(|(k, v)| (k.as_str().to_owned(), text(v)))
        .collect()
}

type Body = UnsyncBoxBody<Bytes, std::io::Error>;

fn text(status: StatusCode, message: &str) -> Response<Body> {
    let body = Full::new(Bytes::from(message.to_owned())).map_err(|e| match e {});
    let mut res = Response::new(body.boxed_unsync());
    *res.status_mut() = status;
    res.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

/// What the pane sets and the proxy reads for each exchange, so a change applies at once.
#[derive(Default)]
pub struct Controls {
    /// Decrypting's CA while it's on; tunnels pass untouched while it's None.
    pub decrypt: Mutex<Option<Arc<Ca>>>,
    pub rules: Mutex<Vec<Rule>>,
    /// Exchanges held at a breakpoint, oldest first, for the pane to let go or drop.
    pub paused: Mutex<Vec<Paused>>,
}

/// An exchange held at a breakpoint, as the text it goes on as.
pub struct Paused {
    pub id: u64,
    /// The answer, not the request.
    pub response: bool,
    /// Its first line, a header a line, a blank line, the body.
    pub text: String,
    done: tokio::sync::oneshot::Sender<String>,
}

impl Paused {
    /// Goes on as `text` says. Dropped instead, it's aborted: the app gets a 502.
    pub fn resume(self) {
        let _ = self.done.send(self.text);
    }
}

const ABORTED: &str = "Aborted at a breakpoint";

impl Controls {
    /// Held for the pane, which lets it go as edited (its first line, headers, body) or
    /// drops it (None).
    async fn pause(
        &self,
        flows: &Flows,
        id: u64,
        first: String,
        headers: &HeaderMap,
        body: &[u8],
        response: bool,
    ) -> Option<(String, HeaderMap, Bytes)> {
        let mut text = format!("{first}\n");
        for (name, value) in pairs(headers) {
            text.push_str(&format!("{name}: {value}\n"));
        }
        // A body that isn't text goes on as it was unless its note is typed over: as text
        // it would come back mangled.
        let note = format!("({} bytes of binary data, sent as they were)", body.len());
        let shown = std::str::from_utf8(body).ok();
        text = format!("{text}\n{}", shown.unwrap_or(&note));
        let (done, edited) = tokio::sync::oneshot::channel();
        let paused = Paused {
            id,
            response,
            text,
            done,
        };
        self.paused.lock().unwrap().push(paused);
        // The pane redraws, showing it.
        flows.update(id, |_| {});
        let edited = edited.await.ok()?;
        let (head, typed) = edited.split_once("\n\n").unwrap_or((edited.as_str(), ""));
        let mut lines = head.lines();
        let first = lines.next().unwrap_or_default().trim().to_owned();
        let mut headers = HeaderMap::new();
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let name = hyper::header::HeaderName::from_bytes(name.trim().as_bytes());
            if let (Ok(name), Ok(value)) = (name, HeaderValue::from_str(value.trim())) {
                headers.append(name, value);
            }
        }
        let body = match shown {
            None if typed.trim() == note => Bytes::copy_from_slice(body),
            _ => Bytes::from(typed.to_owned()),
        };
        Some((first, headers, body))
    }
}

/// Proxyman's tools, as a rule: what to do to an exchange whose URL `matches` it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub on: bool,
    pub url: String,
    pub act: Act,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Act {
    /// Answered from this file, never sent on.
    MapLocal(String),
    /// Sent to this server instead (scheme, host, port), the path and query kept.
    MapRemote(String),
    /// Set on the request; an empty value removes it.
    RequestHeader(String, String),
    /// Set on the answer the app gets; an empty value removes it.
    ResponseHeader(String, String),
    /// Held this long before going on, and the answer at most this fast (0: as fast as
    /// it comes).
    Throttle { delay_ms: u64, kib_per_s: u64 },
    /// Held for the pane to edit and let go: the request before it goes on, the answer
    /// before the app gets it.
    Breakpoint { request: bool, response: bool },
}

/// A rule's URL: found anywhere in the URL, `*` for any run of characters, case aside.
/// An empty one matches nothing, so a rule just added changes nothing yet.
pub fn matches(pattern: &str, url: &str) -> bool {
    let (pattern, url) = (pattern.trim().to_lowercase(), url.to_lowercase());
    let mut at = 0;
    for part in pattern.split('*').filter(|p| !p.is_empty()) {
        match url[at..].find(part) {
            Some(i) => at += i + part.len(),
            None => return false,
        }
    }
    !pattern.is_empty()
}

/// What every connection to the proxy works with.
#[derive(Clone)]
struct Proxy {
    /// Forwards: its proxy, CA file and client certificates.
    clients: Clients,
    flows: Flows,
    controls: Arc<Controls>,
    /// Where it listens, to tell it's its own upstream.
    own: Option<SocketAddr>,
    /// `host:port` apps reach it at, for the CRL its certificates point them to.
    reach: String,
    /// Changes when the proxy stops: tunnels end with it.
    stopped: tokio::sync::watch::Receiver<()>,
}

/// Serves until dropped, its tunnels with it, HTTP and SOCKS on the one port. `clients`
/// forwards: its proxy, CA file and client certificates.
pub async fn serve(listener: TcpListener, clients: Clients, flows: Flows, controls: Arc<Controls>) {
    let own = listener.local_addr().ok();
    // On every interface, apps elsewhere reach it at this machine's address, and so does
    // this machine.
    let reach = match own {
        Some(a) if a.ip().is_unspecified() => {
            let ip = lan_ip().unwrap_or(std::net::Ipv4Addr::LOCALHOST.into());
            SocketAddr::new(ip, a.port()).to_string()
        }
        Some(a) => a.to_string(),
        None => String::new(),
    };
    log::info!("capture: listening on {own:?}, its CRL at {reach}");
    let (_running, stopped) = tokio::sync::watch::channel(());
    let proxy = Proxy {
        clients,
        flows,
        controls,
        own,
        reach,
        stopped,
    };
    let mut connections = tokio::task::JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                // Out of file handles, say: give the open ones time to close.
                log::warn!("capture: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let p = proxy.clone();
        connections.spawn(async move {
            // A SOCKS greeting starts with its version; an HTTP request, with a letter.
            let mut first = [0u8];
            if matches!(stream.peek(&mut first).await, Ok(1)) && matches!(first[0], 4 | 5) {
                if let Err(e) = socks(stream, p).await {
                    log::debug!("capture: SOCKS: {e}");
                }
                return;
            }
            let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                let p = p.clone();
                async move {
                    let ca = p.controls.decrypt.lock().unwrap().clone();
                    let res = match ca {
                        Some(ca) if req.uri().path() == ca.crl_path() => crl(&ca),
                        Some(ca) if req.method() == Method::CONNECT => intercept(req, ca, p),
                        _ => handle(req, &p).await,
                    };
                    Ok::<_, Infallible>(res)
                }
            });
            // HTTP/1.1, or HTTP/2 from its first bytes: gRPC over http:// comes as h2c,
            // with its absolute URL as a proxy's request has.
            let auto = auto::Builder::new(hyper_util::rt::TokioExecutor::new());
            let conn = auto.serve_connection_with_upgrades(TokioIo::new(stream), service);
            if let Err(e) = conn.await {
                log::debug!("capture: {e}");
            }
        });
    }
}

async fn handle(req: Request<Incoming>, p: &Proxy) -> Response<Body> {
    if req.method() == Method::CONNECT {
        return tunnel(req, p).await;
    }
    if req.uri().scheme().is_none() {
        let hint = "This is apitool's capture proxy: set it as the HTTP proxy, not as the server.";
        return text(StatusCode::BAD_REQUEST, hint);
    }
    exchange(req, p).await
}

/// SOCKS 4, 4a and 5 without a login, CONNECT only (what Telegram and browsers ask for):
/// the tunnel then carries what any other does.
async fn socks(mut s: TcpStream, p: Proxy) -> std::io::Result<()> {
    let refused = |why: &str| std::io::Error::other(why.to_owned());
    let target = match s.read_u8().await? {
        5 => {
            let mut methods = vec![0; s.read_u8().await? as usize];
            s.read_exact(&mut methods).await?;
            if !methods.contains(&0) {
                s.write_all(&[5, 0xff]).await?;
                return Err(refused("only without a login"));
            }
            s.write_all(&[5, 0]).await?;
            // Its version, command, a reserved byte and the kind of address.
            let mut head = [0; 4];
            s.read_exact(&mut head).await?;
            let host = match head[3] {
                1 => std::net::Ipv4Addr::from(s.read_u32().await?).to_string(),
                3 => {
                    let mut name = vec![0; s.read_u8().await? as usize];
                    s.read_exact(&mut name).await?;
                    String::from_utf8_lossy(&name).into_owned()
                }
                4 => format!("[{}]", std::net::Ipv6Addr::from(s.read_u128().await?)),
                _ => return Err(refused("an address of an unknown kind")),
            };
            let port = s.read_u16().await?;
            // Bound to 0.0.0.0:0: the app has no use for where the proxy connects from.
            let answer = |code| [5, code, 0, 1, 0, 0, 0, 0, 0, 0];
            if head[1] != 1 {
                s.write_all(&answer(7)).await?;
                return Err(refused("only CONNECT"));
            }
            s.write_all(&answer(0)).await?;
            format!("{host}:{port}")
        }
        _ => {
            let command = s.read_u8().await?;
            let port = s.read_u16().await?;
            let ip = s.read_u32().await?;
            nul_ended(&mut s).await?;
            // 4a: an address of 0.0.0.x, x not 0, means a host name follows.
            let host = match ip {
                1..=255 => nul_ended(&mut s).await?,
                ip => std::net::Ipv4Addr::from(ip).to_string(),
            };
            let granted = command == 1;
            s.write_all(&[0, if granted { 0x5a } else { 0x5b }, 0, 0, 0, 0, 0, 0])
                .await?;
            if !granted {
                return Err(refused("only CONNECT"));
            }
            format!("{host}:{port}")
        }
    };
    let ca = p.controls.decrypt.lock().unwrap().clone();
    inside(s, target, ca, p).await;
    Ok(())
}

/// SOCKS 4's user id and 4a's host name.
async fn nul_ended(s: &mut TcpStream) -> std::io::Result<String> {
    let mut text = Vec::new();
    loop {
        match s.read_u8().await? {
            0 => return Ok(String::from_utf8_lossy(&text).into_owned()),
            _ if text.len() >= 255 => return Err(std::io::Error::other("no end to a name")),
            b => text.push(b),
        }
    }
}

/// A request with its absolute URL: forwarded, unless it came back around.
async fn exchange(req: Request<Incoming>, p: &Proxy) -> Response<Body> {
    let vias = req.headers().get_all(hyper::header::VIA);
    if vias
        .iter()
        .any(|v| v.as_bytes().ends_with(b"apitool-capture"))
    {
        return text(StatusCode::LOOP_DETECTED, LOOP);
    }
    forward(req, p).await
}

const LOOP: &str = "apitool's capture proxy would be its own upstream: in apitool's network \
    settings, pick another proxy or None";

/// Records into a flow as a body goes through, and when it's dropped (the body ended, or
/// a side hung up), how long the exchange took.
struct Tee {
    flows: Flows,
    id: u64,
    started: Instant,
}

impl Tee {
    fn request(&self, chunk: &Bytes) {
        self.flows.update(self.id, |f| f.request.take(chunk));
    }

    fn response(
        &self,
        frame: reqwest::Result<Frame<Bytes>>,
    ) -> Result<Frame<Bytes>, std::io::Error> {
        match frame {
            Ok(frame) => {
                if let Some(chunk) = frame.data_ref() {
                    self.flows.update(self.id, |f| f.response.take(chunk));
                } else if let Some(trailers) = frame.trailers_ref() {
                    let shown = pairs(trailers);
                    self.flows.update(self.id, |f| f.response.trailers = shown);
                }
                Ok(frame)
            }
            Err(e) => {
                let e = error_chain(&e);
                self.flows.update(self.id, |f| f.error = Some(e.clone()));
                Err(std::io::Error::other(e))
            }
        }
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        self.flows.update(self.id, |f| {
            f.elapsed.get_or_insert(elapsed);
        });
    }
}

async fn forward(req: Request<Incoming>, p: &Proxy) -> Response<Body> {
    let (clients, flows, controls) = (&p.clients, &p.flows, &*p.controls);
    let rules = controls.rules.lock().unwrap().clone();
    let started = Instant::now();
    let (mut parts, body) = req.into_parts();
    let url = parts.uri.to_string();
    let id = flows.start(parts.method.as_str(), &url, &parts.headers);
    let fail = |e: String| {
        flows.update(id, |f| {
            (f.error, f.elapsed) = (Some(e.clone()), Some(started.elapsed()));
        });
        text(StatusCode::BAD_GATEWAY, &e)
    };
    let (mut target, mut local, mut pace, mut hold) = (url.clone(), None, (0, 0), (false, false));
    let (mut asked, mut answered, mut applied) = (Vec::new(), Vec::new(), Vec::new());
    for rule in rules.iter().filter(|r| r.on && matches(&r.url, &url)) {
        let act = match &rule.act {
            // The first one answers.
            Act::MapLocal(_) if local.is_some() => continue,
            Act::MapLocal(path) => {
                local = Some(path.clone());
                rule.act.clone()
            }
            Act::MapRemote(to) => match remap(&url, to) {
                Ok(to) => {
                    target = to;
                    Act::MapRemote(target.clone())
                }
                Err(e) => return fail(e),
            },
            Act::RequestHeader(name, value) => {
                asked.push((name.clone(), value.clone()));
                rule.act.clone()
            }
            Act::ResponseHeader(name, value) => {
                answered.push((name.clone(), value.clone()));
                rule.act.clone()
            }
            Act::Throttle {
                delay_ms,
                kib_per_s,
            } => {
                pace = (*delay_ms, *kib_per_s);
                rule.act.clone()
            }
            Act::Breakpoint { request, response } => {
                hold = (hold.0 || *request, hold.1 || *response);
                rule.act.clone()
            }
        };
        applied.push(act);
    }
    if !applied.is_empty() {
        flows.update(id, |f| f.applied = applied);
    }
    tokio::time::sleep(Duration::from_millis(pace.0)).await;
    let ok = |id| Answer {
        flows,
        id,
        started,
        rate: pace.1,
    };
    if let Some(path) = local {
        if let Err(e) = crate::uploads::reach(&path) {
            return fail(e);
        }
        let body = match tokio::fs::read(&path).await {
            Ok(body) => body,
            Err(e) => return fail(format!("{path}: {e}")),
        };
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        let mut headers = HeaderMap::new();
        if let Ok(mime) = HeaderValue::from_str(mime.as_ref()) {
            headers.insert(hyper::header::CONTENT_TYPE, mime);
        }
        // Its length known, as a file server tells it: streamed, it went out chunked.
        headers.insert(hyper::header::CONTENT_LENGTH, body.len().into());
        set_headers(&mut headers, &answered);
        let (status, headers, body) = match hold.1 {
            true => match held(controls, flows, id, StatusCode::OK, headers, body.into()).await {
                Ok(answer) => answer,
                Err(e) => return fail(e),
            },
            false => (StatusCode::OK, headers, Bytes::from(body)),
        };
        return ok(id).send(status, headers, body.into());
    }
    let (mut method, mut headers) = (parts.method, parts.headers);
    // The one hop-by-hop header HTTP/2 lets through, which gRPC's servers ask for.
    let trailers = (headers.get(hyper::header::TE)).is_some_and(|te| te == "trailers");
    // A WebSocket's handshake asks the server to switch, in the headers of the hop it
    // switches: asked again on the proxy's own.
    let upgrade = (headers.get(hyper::header::UPGRADE).cloned())
        .filter(|_| parts.version == hyper::Version::HTTP_11);
    for name in HOP_BY_HOP.iter().chain(&["host"]) {
        headers.remove(*name);
    }
    if trailers {
        headers.insert(hyper::header::TE, HeaderValue::from_static("trailers"));
    }
    if let Some(upgrade) = &upgrade {
        headers.insert(
            hyper::header::CONNECTION,
            HeaderValue::from_static("upgrade"),
        );
        headers.insert(hyper::header::UPGRADE, upgrade.clone());
    }
    set_headers(&mut headers, &asked);
    // A GET's empty body stays absent: streamed, it would go out chunked.
    let sent = if hold.0 {
        let body = match body.collect().await {
            Ok(body) => body.to_bytes(),
            Err(e) => return fail(e.to_string()),
        };
        flows.update(id, |f| f.request.take(&body));
        // Counted again for what's typed.
        headers.remove(hyper::header::CONTENT_LENGTH);
        let first = format!("{method} {target}");
        let edited = controls
            .pause(flows, id, first, &headers, &body, false)
            .await;
        let Some((first, edited, body)) = edited else {
            return fail(ABORTED.to_owned());
        };
        let (verb, url) = first.split_once(' ').unwrap_or((first.as_str(), ""));
        method = match Method::from_bytes(verb.as_bytes()) {
            Ok(method) => method,
            Err(e) => return fail(format!("{verb}: {e}")),
        };
        (target, headers) = (url.trim().to_owned(), edited);
        Some(reqwest::Body::from(body))
    } else if body.is_end_stream() {
        None
    } else {
        let tee = Tee {
            flows: flows.clone(),
            id,
            started,
        };
        let chunks = BodyStream::new(body).filter_map(move |frame| {
            let chunk = match frame {
                Ok(frame) => frame.into_data().ok().map(Ok),
                Err(e) => Some(Err(e)),
            };
            if let Some(Ok(chunk)) = &chunk {
                tee.request(chunk);
            }
            std::future::ready(chunk)
        });
        Some(reqwest::Body::wrap_stream(chunks))
    };
    headers.append(hyper::header::VIA, HeaderValue::from_static(VIA));
    let version = match parts.version {
        _ if upgrade.is_some() => HttpVersion::Http1,
        // h2c: plain http:// has no TLS to offer HTTP/2 in, and gRPC needs it.
        hyper::Version::HTTP_2 if target.starts_with("http://") => HttpVersion::Http2,
        _ => HttpVersion::Auto,
    };
    let client = match clients.forward_for(&target, version) {
        Ok(client) => client,
        Err(e) => return fail(e),
    };
    let mut send = client.request(method, &target).headers(headers);
    if let Some(sent) = sent {
        send = send.body(sent);
    }
    let res = match send.send().await {
        Ok(res) => res,
        Err(e) => return fail(error_chain(&e)),
    };
    let app = parts.extensions.remove::<hyper::upgrade::OnUpgrade>();
    if let (StatusCode::SWITCHING_PROTOCOLS, Some(app)) = (res.status(), app) {
        return switch(res, app, id, started, p);
    }
    let mut headers = HeaderMap::new();
    for (name, value) in res.headers() {
        if !HOP_BY_HOP.contains(&name.as_str()) {
            headers.append(name, value.clone());
        }
    }
    set_headers(&mut headers, &answered);
    let status = res.status();
    if !hold.1 {
        let body = Response::<reqwest::Body>::from(res).into_body();
        return ok(id).send(status, headers, body);
    }
    let body = match res.bytes().await {
        Ok(body) => body,
        Err(e) => return fail(error_chain(&e)),
    };
    match held(controls, flows, id, status, headers, body).await {
        Ok((status, headers, body)) => ok(id).send(status, headers, body.into()),
        Err(e) => fail(e),
    }
}

/// A 101: once both sides have switched, what they send each other goes through untouched
/// and counted, as in a tunnel, and read as a WebSocket's messages as it passes.
fn switch(
    res: reqwest::Response,
    app: hyper::upgrade::OnUpgrade,
    id: u64,
    started: Instant,
    p: &Proxy,
) -> Response<Body> {
    // All of them, Upgrade and Connection too: they say what the app switches to.
    let headers = res.headers().clone();
    let shown = pairs(&headers);
    let status = res.status();
    p.flows.update(id, |f| {
        (f.status, f.response.headers) = (Some(status.as_u16()), shown);
    });
    let (flows, stopped) = (p.flows.clone(), p.stopped.clone());
    // MQTT's subprotocol is "mqtt" (3.1's "mqttv3.1"): its packets ride binary messages.
    let protocol = headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok());
    let carries = match protocol.is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("mqtt"))
    {
        true => Carries::MqttWebSocket,
        false => Carries::WebSocket,
    };
    tokio::spawn(async move {
        let joined = async {
            let server = res.upgrade().await.map_err(|e| error_chain(&e))?;
            let app = TokioIo::new(app.await.map_err(|e| e.to_string())?);
            both_ways(app, server, carries, id, &flows, stopped).await
        };
        let result = joined.await;
        flows.update(id, |f| {
            // After a Close the socket is done with: a side then going without TLS's
            // close_notify (apitool's own client does) or with a reset is just leaving.
            if let (Err(e), None) = (result, f.close()) {
                f.error = Some(e);
            }
            f.elapsed = Some(started.elapsed());
        });
    });
    let mut out = Response::new(
        http_body_util::Empty::new()
            .map_err(|e| match e {})
            .boxed_unsync(),
    );
    (*out.status_mut(), *out.headers_mut()) = (status, headers);
    out
}

/// An answer held at a breakpoint, a server's or a mapped file's: as the pane lets it go,
/// or why the app gets none.
async fn held(
    controls: &Controls,
    flows: &Flows,
    id: u64,
    status: StatusCode,
    mut headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap, Bytes), String> {
    // Counted again for what's typed.
    headers.remove(hyper::header::CONTENT_LENGTH);
    let reason = status.canonical_reason().unwrap_or_default();
    let first = format!("{} {reason}", status.as_u16());
    let edited = (controls.pause(flows, id, first, &headers, &body, true)).await;
    let (first, mut headers, body) = edited.ok_or(ABORTED)?;
    let code = first.split_whitespace().next().unwrap_or_default();
    let Ok(status) = StatusCode::from_bytes(code.as_bytes()) else {
        return Err(format!("{code}: not a status"));
    };
    headers.insert(hyper::header::CONTENT_LENGTH, body.len().into());
    Ok((status, headers, body))
}

/// The answer as the app gets it, kept in its flow as it goes.
struct Answer<'a> {
    flows: &'a Flows,
    id: u64,
    started: Instant,
    /// KiB/s at most; 0, as fast as it comes.
    rate: u64,
}

impl Answer<'_> {
    fn send(self, status: StatusCode, headers: HeaderMap, body: reqwest::Body) -> Response<Body> {
        let shown = pairs(&headers);
        self.flows.update(self.id, |f| {
            (f.status, f.response.headers) = (Some(status.as_u16()), shown);
        });
        let tee = Tee {
            flows: self.flows.clone(),
            id: self.id,
            started: self.started,
        };
        let rate = self.rate;
        let paced = BodyStream::new(body).then(move |frame| async move {
            if let (1.., Ok(Some(chunk))) = (rate, frame.as_ref().map(Frame::data_ref)) {
                let took = chunk.len() as f64 / (rate as f64 * 1024.0);
                tokio::time::sleep(Duration::from_secs_f64(took)).await;
            }
            frame
        });
        let body = StreamBody::new(paced.map(move |frame| tee.response(frame)));
        let mut res = Response::new(body.boxed_unsync());
        (*res.status_mut(), *res.headers_mut()) = (status, headers);
        res
    }
}

/// Header rules in order: set, or removed when the value is empty. What can't be a header
/// is left out.
fn set_headers(headers: &mut HeaderMap, rules: &[(String, String)]) {
    for (name, value) in rules {
        let Ok(name) = hyper::header::HeaderName::from_bytes(name.trim().as_bytes()) else {
            continue;
        };
        if value.is_empty() {
            headers.remove(&name);
        } else if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(name, value);
        }
    }
}

/// `url` sent to `to`'s server: its scheme, host and port, the path and query kept.
fn remap(url: &str, to: &str) -> Result<String, String> {
    let to = reqwest::Url::parse(to.trim()).map_err(|e| format!("Map Remote {to}: {e}"))?;
    let url = reqwest::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
    let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    Ok(format!(
        "{}{}{query}",
        to.origin().ascii_serialization(),
        url.path()
    ))
}

/// CONNECT: the bytes go both ways untouched, counted when the tunnel closes.
async fn tunnel(req: Request<Incoming>, p: &Proxy) -> Response<Body> {
    let started = Instant::now();
    let Some(target) = req.uri().authority().map(|a| a.to_string()) else {
        return text(StatusCode::BAD_REQUEST, "CONNECT takes host:port");
    };
    let flows = &p.flows;
    let id = flows.start("CONNECT", &target, req.headers());
    let upstream = match connect(&p.clients.route, &target, p.own).await {
        Ok(stream) => stream,
        Err(e) => {
            flows.update(id, |f| {
                (f.error, f.elapsed) = (Some(e.clone()), Some(started.elapsed()));
            });
            return text(StatusCode::BAD_GATEWAY, &e);
        }
    };
    flows.update(id, |f| f.status = Some(200));
    let p = p.clone();
    tokio::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => pipe(TokioIo::new(upgraded), upstream, id, started, &p).await,
            Err(e) => p.flows.update(id, |f| {
                (f.error, f.elapsed) = (Some(e.to_string()), Some(started.elapsed()));
            }),
        }
    });
    Response::new(
        http_body_util::Empty::new()
            .map_err(|e| match e {})
            .boxed_unsync(),
    )
}

/// The tunnel flow `id`'s bytes, both ways until both sides close, counted as they go, and
/// read as MQTT's packets if that's what the app speaks.
async fn pipe(
    app: impl AsyncRead + AsyncWrite + Unpin,
    upstream: impl AsyncRead + AsyncWrite + Unpin,
    id: u64,
    started: Instant,
    p: &Proxy,
) {
    let stopped = p.stopped.clone();
    let result = both_ways(app, upstream, Carries::Unknown, id, &p.flows, stopped).await;
    p.flows.update(id, |f| {
        // The proxy sees bytes, not the protocol's goodbye: once they went both ways the
        // tunnel worked, and a reset then (an MQTT client's hang-up, Windows' 10053) is
        // how it ended. One that never carried an answer failed.
        if let Err(e) = result {
            match f.request.size > 0 && f.response.size > 0 {
                true => f.ended = Some(e),
                false => f.error = Some(e),
            }
        }
        f.elapsed = Some(started.elapsed());
    });
}

/// What two joined sides carry, which says how to read their messages as they pass.
#[derive(Clone, Copy, PartialEq)]
enum Carries {
    /// A tunnel's bytes: MQTT should the app's first ones be its CONNECT.
    Unknown,
    WebSocket,
    /// A WebSocket whose binary messages carry MQTT's packets.
    MqttWebSocket,
}

/// `app` and `server` joined until both are done, or one fails or the capture stops; what
/// went through counted into flow `id` as it goes, so an end in error keeps it, and read
/// as what it `carries`.
async fn both_ways(
    app: impl AsyncRead + AsyncWrite,
    server: impl AsyncRead + AsyncWrite,
    carries: Carries,
    id: u64,
    flows: &Flows,
    mut stopped: tokio::sync::watch::Receiver<()>,
) -> Result<(), String> {
    let (app_in, app_out) = tokio::io::split(app);
    let (server_in, server_out) = tokio::io::split(server);
    let level = OnceLock::new();
    let up = relay(
        app_in,
        server_out,
        Reading::new(true, carries, &level),
        id,
        flows,
    );
    let down = relay(
        server_in,
        app_out,
        Reading::new(false, carries, &level),
        id,
        flows,
    );
    tokio::select! {
        done = async { tokio::try_join!(up, down) } => done.map(|_| ()).map_err(|e| e.to_string()),
        _ = stopped.changed() => Err("capture stopped".to_owned()),
    }
}

/// One way, the app's or the server's (`reading` says which): what `from` sends goes on to
/// `to` untouched, read and counted once it has.
async fn relay(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut reading: Reading<'_>,
    id: u64,
    flows: &Flows,
) -> std::io::Result<()> {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            // As copy_bidirectional does: the other side learns nothing more comes, and
            // may still answer. One gone already can't be told, which is no failure.
            let _ = to.shutdown().await;
            return Ok(());
        }
        // Read before it goes on: a broker answers the CONNECT that tells the level its
        // side is read by only once it has it.
        let got = reading.feed(&buf[..n]);
        to.write_all(&buf[..n]).await?;
        flows.update(id, |f| {
            match reading.sent {
                true => f.request.size += n as u64,
                false => f.response.size += n as u64,
            }
            f.mqtt = f.mqtt.or(reading.level.get().copied());
            f.keep(got);
        });
    }
}

/// One side's bytes read as they pass: a WebSocket's frames, or MQTT's packets.
struct Reading<'a> {
    /// The app's side; else the server's.
    sent: bool,
    ws: Option<Reader>,
    mqtt: Option<mqtt::Packets>,
    /// The app's first bytes in a tunnel, until they tell whether it speaks MQTT.
    first: Option<Vec<u8>>,
    /// MQTT's level, from the app's CONNECT: the broker's side is read by it.
    level: &'a OnceLock<u8>,
    /// MQTT in a WebSocket's binary messages.
    in_ws: bool,
}

impl<'a> Reading<'a> {
    fn new(sent: bool, carries: Carries, level: &'a OnceLock<u8>) -> Self {
        let in_ws = carries == Carries::MqttWebSocket;
        let ws = (carries != Carries::Unknown).then(|| Reader {
            sent,
            ..Default::default()
        });
        Self {
            sent,
            ws,
            mqtt: (in_ws && sent).then(mqtt::Packets::app),
            first: (sent && carries == Carries::Unknown).then(Vec::new),
            level,
            in_ws,
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<StreamMessage> {
        if let Some(ws) = &mut self.ws {
            let got = ws.feed(bytes);
            if !self.in_ws {
                return got;
            }
            return got.into_iter().flat_map(|m| self.packets_in(m)).collect();
        }
        if self.mqtt.is_none() {
            let start = match (&mut self.first, self.level.get()) {
                (Some(first), _) => {
                    first.extend_from_slice(bytes);
                    match mqtt::connect_starts(first) {
                        None => return Vec::new(),
                        Some(starts) => {
                            let first = self.first.take().unwrap_or_default();
                            starts.then(|| (mqtt::Packets::app(), first))
                        }
                    }
                }
                (None, Some(&level)) if !self.sent => {
                    Some((mqtt::Packets::broker(level), bytes.to_vec()))
                }
                (None, _) => None,
            };
            let Some((mut packets, bytes)) = start else {
                return Vec::new();
            };
            let got = packets.feed(&bytes, self.level);
            self.mqtt = Some(packets);
            return got;
        }
        (self.mqtt.as_mut()).map_or_else(Vec::new, |m| m.feed(bytes, self.level))
    }

    /// The packets a WebSocket message carries, or the message itself when it's no MQTT
    /// (a Close, a ping) or can't be read as it (the broker's before the level is known, one
    /// cut at `MAX_BODY`). After a cut, reading starts again at the next message: clients
    /// send a packet a message.
    fn packets_in(&mut self, m: StreamMessage) -> Vec<StreamMessage> {
        if m.opcode != 2 && m.opcode != 0 {
            return vec![m];
        }
        if m.size > m.data.len() as u64 {
            self.mqtt = None;
            return vec![m];
        }
        if self.mqtt.is_none()
            && let Some(&level) = self.level.get()
        {
            self.mqtt = Some(mqtt::Packets::new(self.sent, Some(level)));
        }
        match &mut self.mqtt {
            Some(packets) => packets.feed(&m.data, self.level),
            None => vec![m],
        }
    }
}

/// A WebSocket's messages read out of what one side sends as it passes (RFC 6455): frames
/// come cut anywhere, a message in several, control frames between them.
#[derive(Default)]
struct Reader {
    sent: bool,
    /// A frame's header so far.
    head: Vec<u8>,
    /// The frame whose payload is coming.
    frame: Option<Part>,
    /// A message whose last frame hasn't come, and whether it's compressed.
    message: Option<(StreamMessage, bool)>,
    /// permessage-deflate's window, kept from one message to the next.
    inflate: Option<flate2::Decompress>,
    /// A message cut at `MAX_BODY` left the window unknown: later ones stay packed.
    lost: bool,
}

struct Part {
    fin: bool,
    /// permessage-deflate's mark, on a message's first frame.
    rsv1: bool,
    opcode: u8,
    /// An app's frames are masked; a server's aren't.
    mask: Option<[u8; 4]>,
    left: u64,
    seen: u64,
    data: Vec<u8>,
}

impl Reader {
    fn feed(&mut self, mut bytes: &[u8]) -> Vec<StreamMessage> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let Some(part) = &mut self.frame else {
                self.head.push(bytes[0]);
                bytes = &bytes[1..];
                if let Some(part) = header(&self.head) {
                    self.head.clear();
                    let empty = part.left == 0;
                    self.frame = Some(part);
                    if empty {
                        self.end_frame(&mut out);
                    }
                }
                continue;
            };
            let n = part.left.min(bytes.len() as u64) as usize;
            let room = MAX_BODY.saturating_sub(part.data.len()).min(n);
            for (i, b) in bytes[..room].iter().enumerate() {
                let key = part
                    .mask
                    .map_or(0, |m| m[((part.seen + i as u64) % 4) as usize]);
                part.data.push(b ^ key);
            }
            (part.seen, part.left) = (part.seen + n as u64, part.left - n as u64);
            bytes = &bytes[n..];
            if part.left == 0 {
                self.end_frame(&mut out);
            }
        }
        out
    }

    fn end_frame(&mut self, out: &mut Vec<StreamMessage>) {
        let Some(part) = self.frame.take() else {
            return;
        };
        let sent = self.sent;
        let message = |opcode| StreamMessage {
            at: SystemTime::now(),
            sent,
            opcode,
            data: Vec::new(),
            size: 0,
            mqtt: None,
        };
        // Control frames stand alone, between a message's frames too.
        let (mut m, packed) = match part.opcode {
            8.. => (message(part.opcode), false),
            0 => (self.message.take()).unwrap_or_else(|| (message(0), part.rsv1)),
            opcode => (message(opcode), part.rsv1),
        };
        let room = MAX_BODY.saturating_sub(m.data.len());
        m.data
            .extend_from_slice(&part.data[..part.data.len().min(room)]);
        m.size += part.seen;
        if !part.fin && part.opcode < 8 {
            self.message = Some((m, packed));
            return;
        }
        if packed && let Some(data) = self.unpack(&m) {
            m.data = data;
        }
        out.push(m);
    }

    /// permessage-deflate: raw DEFLATE ending in a sync flush whose last four bytes were
    /// left off. Read with the window kept, which reads a sender that resets its own
    /// (no_context_takeover) just as well.
    fn unpack(&mut self, m: &StreamMessage) -> Option<Vec<u8>> {
        if self.lost || m.size > m.data.len() as u64 {
            self.lost = true;
            return None;
        }
        let d = (self.inflate).get_or_insert_with(|| flate2::Decompress::new(false));
        let input = [&m.data[..], &[0, 0, 0xff, 0xff]].concat();
        let (mut out, mut at) = (Vec::new(), 0);
        // Until it gives no more: input all taken can still have output to come.
        loop {
            out.reserve(16 * 1024);
            let (read, wrote) = (d.total_in(), d.total_out());
            let flush = flate2::FlushDecompress::Sync;
            if d.decompress_vec(&input[at..], &mut out, flush).is_err() {
                break;
            }
            at += (d.total_in() - read) as usize;
            let stuck = d.total_in() == read && d.total_out() == wrote;
            if stuck || out.len() >= MAX_BODY {
                break;
            }
        }
        // Not all of it read: the window from here on is unknown.
        self.lost = at < input.len();
        out.shrink_to_fit();
        (!self.lost).then_some(out)
    }
}

/// A frame's header once `head` holds all of it: two bytes, then its length's 2 or 8 more
/// past 125, then the mask's 4 if masked.
fn header(head: &[u8]) -> Option<Part> {
    let (&b0, &b1) = (head.first()?, head.get(1)?);
    let ext = match b1 & 0x7f {
        126 => 2,
        127 => 8,
        _ => 0,
    };
    let masked = b1 & 0x80 != 0;
    let at = 2 + ext;
    let all = at + if masked { 4 } else { 0 };
    if head.len() < all {
        return None;
    }
    let left = match ext {
        2 => u16::from_be_bytes([head[2], head[3]]) as u64,
        8 => u64::from_be_bytes(head[2..10].try_into().ok()?),
        _ => (b1 & 0x7f) as u64,
    };
    Some(Part {
        fin: b0 & 0x80 != 0,
        rsv1: b0 & 0x40 != 0,
        opcode: b0 & 0x0f,
        mask: masked.then(|| head[at..all].try_into().ok()).flatten(),
        left,
        seen: 0,
        data: Vec::new(),
    })
}

/// This machine's address on its network, for other devices to reach the capture at: the
/// one it would send from to the internet. The socket is only pointed, nothing is sent.
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    // TEST-NET-1: never answered, and any default route covers it.
    probe.connect("192.0.2.1:9").ok()?;
    probe.local_addr().ok().map(|a| a.ip())
}

/// To `target` (`host:port`) the way the network settings send https there: directly, or
/// through an http:// proxy's own CONNECT.
async fn connect(
    route: &Route,
    target: &str,
    own: Option<SocketAddr>,
) -> Result<TcpStream, String> {
    let probe =
        reqwest::Url::parse(&format!("https://{target}")).map_err(|e| format!("{target}: {e}"))?;
    let Some((proxy, login)) = route.proxy_for(&probe) else {
        return (TcpStream::connect(target).await).map_err(|e| format!("{target}: {e}"));
    };
    let (Some(host), Some(port)) = (proxy.host_str(), proxy.port_or_known_default()) else {
        return Err(format!("proxy {proxy}: no host"));
    };
    if proxy.scheme() != "http" {
        return Err(format!(
            "tunnels go through http:// proxies only, not {proxy}"
        ));
    }
    let at = format!("proxy {host}:{port}");
    let mut s = (TcpStream::connect((host, port)).await).map_err(|e| format!("{at}: {e}"))?;
    // On every interface, it's itself at any of this machine's addresses: then the
    // connection comes from the address it went to.
    let itself = |p: SocketAddr| {
        own.is_some_and(|own| {
            p == own
                || (own.ip().is_unspecified()
                    && p.port() == own.port()
                    && s.local_addr().is_ok_and(|l| l.ip() == p.ip()))
        })
    };
    if s.peer_addr().is_ok_and(itself) {
        return Err(LOOP.to_owned());
    }
    let auth = match login {
        Some((user, password)) => {
            let pair =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
            format!("Proxy-Authorization: Basic {pair}\r\n")
        }
        None => String::new(),
    };
    let ask = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n");
    s.write_all(ask.as_bytes())
        .await
        .map_err(|e| format!("{at}: {e}"))?;
    // A byte at a time: what comes after the head is the tunnel's, not this answer's.
    let (mut head, mut byte) = (Vec::new(), [0u8]);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 {
            return Err(format!("{at}: no end to its answer"));
        }
        s.read_exact(&mut byte)
            .await
            .map_err(|e| format!("{at}: {e}"))?;
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head);
    let line = head.lines().next().unwrap_or_default();
    match line.split_whitespace().nth(1) {
        Some("200") => Ok(s),
        _ => Err(format!("{at} refused the tunnel: {line}")),
    }
}

/// The CA that signs a certificate for each host an app opens HTTPS to. The app must trust
/// it, so it is made once and kept (see `generate` and `load`).
pub struct Ca {
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    cert: CertificateDer<'static>,
    pem: String,
    /// One certificate per host and where its CRL is, made on its first tunnel.
    hosts: Mutex<HashMap<(String, String), Arc<rustls::ServerConfig>>>,
    /// Where the proxy answers with this CA's CRL, named after the CA: Windows keeps a
    /// CRL by its URL, and a new CA's must not be checked against the old one's.
    crl_path: String,
}

impl Ca {
    /// A new CA, its certificate and key as PEM, for `load`.
    pub fn generate() -> Result<(String, String), String> {
        let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
        let mut params = ca_params();
        // Ten years: re-trusting a new CA in every app is the chore this saves.
        valid_for(&mut params, 10 * 365);
        let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
        Ok((cert.pem(), key.serialize_pem()))
    }

    pub fn load(cert: &str, key: &str) -> Result<Self, String> {
        let bad = |e: &dyn std::fmt::Display| format!("apitool's capture CA: {e}");
        let key = rcgen::KeyPair::from_pem(key).map_err(|e| bad(&e))?;
        let der = CertificateDer::from_pem_slice(cert.as_bytes()).map_err(|e| bad(&e))?;
        let digest = ring::digest::digest(&ring::digest::SHA256, &der);
        let name: String = (digest.as_ref()[..8].iter())
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(Self {
            // Its name, key usages and key are all a signature needs of it: the same
            // params as `generate` made it with.
            issuer: rcgen::Issuer::new(ca_params(), key),
            cert: der,
            pem: cert.to_owned(),
            hosts: Mutex::default(),
            crl_path: format!("/apitool-capture-ca/{name}.crl"),
        })
    }

    /// The certificate to export, for apps to trust.
    pub fn pem(&self) -> &str {
        &self.pem
    }

    fn crl_path(&self) -> &str {
        &self.crl_path
    }

    /// A CRL revoking nothing, freshly signed.
    fn crl(&self) -> Result<Vec<u8>, String> {
        let since = (SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
        let now = rcgen::date_time_ymd(1970, 1, 1) + since;
        let params = rcgen::CertificateRevocationListParams {
            this_update: now - Duration::from_secs(86_400),
            // Windows keeps it until then.
            next_update: now + Duration::from_secs(7 * 86_400),
            // Increasing from one to the next, as the CRL number must.
            crl_number: rcgen::SerialNumber::from(now.unix_timestamp().to_be_bytes().to_vec()),
            issuing_distribution_point: None,
            revoked_certs: Vec::new(),
            key_identifier_method: rcgen::KeyIdMethod::Sha256,
        };
        let crl = params.signed_by(&self.issuer).map_err(|e| e.to_string())?;
        Ok(crl.der().to_vec())
    }

    /// `host`'s certificate, pointing to the CRL at `reach` (`host:port`): Windows' TLS,
    /// in curl, git and .NET, refuses a certificate whose revocation it can't check.
    fn config_for(&self, host: &str, reach: &str) -> Result<Arc<rustls::ServerConfig>, String> {
        let mut hosts = self.hosts.lock().unwrap();
        let kept = (host.to_owned(), reach.to_owned());
        if let Some(config) = hosts.get(&kept) {
            return Ok(config.clone());
        }
        let fail = |e: &dyn std::fmt::Display| format!("a certificate for {host}: {e}");
        let key = rcgen::KeyPair::generate().map_err(|e| fail(&e))?;
        let mut params =
            rcgen::CertificateParams::new(vec![host.to_owned()]).map_err(|e| fail(&e))?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, host);
        // What Apple's and Chrome's checks ask of a server certificate: a SAN, server auth,
        // at most 825 days.
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.use_authority_key_identifier_extension = true;
        params.crl_distribution_points = vec![rcgen::CrlDistributionPoint {
            uris: vec![format!("http://{reach}{}", self.crl_path)],
        }];
        valid_for(&mut params, 365);
        let cert = params.signed_by(&key, &self.issuer).map_err(|e| fail(&e))?;
        let chain = vec![cert.der().clone(), self.cert.clone()];
        let key = PrivateKeyDer::try_from(key.serialize_der()).map_err(|e| fail(&e))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = (rustls::ServerConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .and_then(|b| b.with_no_client_auth().with_single_cert(chain, key))
            .map_err(|e| fail(&e))?;
        // HTTP/2 when the app offers it, as gRPC must; else HTTP/1.1.
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let config = Arc::new(config);
        hosts.insert(kept, config.clone());
        Ok(config)
    }
}

/// The CRL, as Windows fetches it before trusting a certificate of the CA's.
fn crl(ca: &Ca) -> Response<Body> {
    match ca.crl() {
        Ok(der) => {
            let body = Full::new(Bytes::from(der)).map_err(|e| match e {});
            let mut res = Response::new(body.boxed_unsync());
            let kind = HeaderValue::from_static("application/pkix-crl");
            res.headers_mut().insert(hyper::header::CONTENT_TYPE, kind);
            res
        }
        Err(e) => text(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

fn ca_params() -> rcgen::CertificateParams {
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    (params.distinguished_name).push(rcgen::DnType::CommonName, "apitool capture CA");
    (params.distinguished_name).push(rcgen::DnType::OrganizationName, "apitool");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    params
}

/// From a day ago, for a clock a little behind, for `days`.
fn valid_for(params: &mut rcgen::CertificateParams, days: u64) {
    let since = (SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
    let now = rcgen::date_time_ymd(1970, 1, 1) + since;
    params.not_before = now - Duration::from_secs(86_400);
    params.not_after = now + Duration::from_secs(days * 86_400);
}

/// CONNECT while decrypting: answered at once, then what the app sends decides (`inside`).
fn intercept(req: Request<Incoming>, ca: Arc<Ca>, p: Proxy) -> Response<Body> {
    let Some(authority) = req.uri().authority().map(|a| a.to_string()) else {
        return text(StatusCode::BAD_REQUEST, "CONNECT takes host:port");
    };
    tokio::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => inside(TokioIo::new(upgraded), authority, Some(ca), p).await,
            Err(e) => log::debug!("capture: {e}"),
        }
    });
    Response::new(
        http_body_util::Empty::new()
            .map_err(|e| match e {})
            .boxed_unsync(),
    )
}

/// How long a tunnel waits for the app to speak first: a server that does (SMTP, MySQL)
/// is relayed to after that.
const FIRST_WORD: Duration = Duration::from_millis(500);

/// What an app sends into the tunnel it opened to `target` (`host:port`): TLS ends here
/// with a certificate from `ca`, if decrypting; plain HTTP is read as flows; anything
/// else, Telegram's own protocol say, is relayed as it is.
async fn inside(
    mut app: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    target: String,
    ca: Option<Arc<Ca>>,
    p: Proxy,
) {
    let started = Instant::now();
    let mut first = [0u8];
    let front = match tokio::time::timeout(FIRST_WORD, app.read(&mut first)).await {
        // Gone without a word.
        Ok(Ok(0) | Err(_)) => return,
        Ok(Ok(_)) => Some(first[0]),
        Err(_) => None,
    };
    let app = Rewound {
        front: front.map(|b| vec![b]).unwrap_or_default(),
        inner: app,
    };
    let (host, port) = split_target(&target);
    match (front, ca) {
        // A TLS handshake's first record.
        (Some(0x16), Some(ca)) => decrypt(app, &target, ca, started, p).await,
        (Some(b), _) if b.is_ascii_uppercase() => {
            let origin = match port {
                80 => format!("http://{host}"),
                _ => format!("http://{target}"),
            };
            requests(TokioIo::new(app), origin, &p).await;
        }
        _ => {
            let id = p.flows.start("CONNECT", &target, &HeaderMap::new());
            match connect(&p.clients.route, &target, p.own).await {
                Ok(upstream) => {
                    p.flows.update(id, |f| f.status = Some(200));
                    pipe(app, upstream, id, started, &p).await;
                }
                Err(e) => p.flows.update(id, |f| {
                    (f.error, f.elapsed) = (Some(e), Some(started.elapsed()));
                }),
            }
        }
    }
}

/// `host:port` as its host (brackets kept on IPv6) and port, 443 if it has none.
fn split_target(target: &str) -> (&str, u16) {
    match target.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !port.contains(']') => {
            (host, port.parse().unwrap_or(443))
        }
        _ => (target, 443),
    }
}

/// The app's TLS ends here, with a certificate for the host it named (its SNI, else the
/// tunnel's), and each request inside goes on as any other, its URL https://; what isn't
/// HTTP (MQTT's 8883) goes on over TLS of the proxy's own (`relay_tls`). A handshake the
/// app broke off is a flow with why.
async fn decrypt(
    app: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    target: &str,
    ca: Arc<Ca>,
    started: Instant,
    p: Proxy,
) {
    let (host, port) = split_target(target);
    let accepted = async {
        let acceptor = rustls::server::Acceptor::default();
        let start = (tokio_rustls::LazyConfigAcceptor::new(acceptor, app).await)
            .map_err(|e| e.to_string())?;
        // An app that tunnels to an address (SOCKS 4, Telegram) still names the host here.
        let named = start.client_hello().server_name().map(str::to_owned);
        let name = named.unwrap_or_else(|| host.trim_matches(['[', ']']).to_owned());
        let config = ca.config_for(&name, &p.reach)?;
        let tls = (start.into_stream(config).await)
            .map_err(|e| format!("{e} (does the app trust apitool's CA?)"))?;
        Ok::<_, String>((tls, name))
    };
    let (tls, name) = match accepted.await {
        Ok(accepted) => accepted,
        Err(e) => {
            let id = p.flows.start("CONNECT", target, &HeaderMap::new());
            p.flows.update(id, |f| {
                (f.error, f.elapsed) = (Some(e), Some(started.elapsed()));
            });
            return;
        }
    };
    // HTTP when ALPN says so (browsers preconnect, and speak only later); else by what the
    // app says first, as `inside` tells it, a server that speaks first included.
    let http = tls.get_ref().1.alpn_protocol().is_some();
    let mut tls = tls;
    let front = match http {
        true => None,
        false => {
            let mut first = [0u8];
            match tokio::time::timeout(FIRST_WORD, tls.read(&mut first)).await {
                Ok(Ok(0) | Err(_)) => return,
                Ok(Ok(_)) => Some(first[0]),
                Err(_) => None,
            }
        }
    };
    let app = Rewound {
        front: front.map(|b| vec![b]).unwrap_or_default(),
        inner: tls,
    };
    if !http && !front.is_some_and(|b| b.is_ascii_uppercase()) {
        return relay_tls(app, target, &name, started, p).await;
    }
    let name = match name.parse::<std::net::Ipv6Addr>() {
        Ok(_) => format!("[{name}]"),
        Err(_) => name,
    };
    let origin = match port {
        443 => format!("https://{name}"),
        _ => format!("https://{name}:{port}"),
    };
    requests(TokioIo::new(app), origin, &p).await;
}

/// What an app's decrypted TLS to `target` carries that isn't HTTP: on to it over TLS to
/// `name` with the network settings' trust and client certificate, as a tunnel flow, read
/// as MQTT's packets if it's that.
async fn relay_tls(
    app: impl AsyncRead + AsyncWrite + Unpin,
    target: &str,
    name: &str,
    started: Instant,
    p: Proxy,
) {
    let id = p.flows.start("CONNECT", target, &HeaderMap::new());
    let upstream = async {
        let tcp = connect(&p.clients.route, target, p.own).await?;
        let net = p.clients.network();
        let ring = rustls::crypto::ring::default_provider();
        let cert = net.cert_for(&format!("https://{target}"));
        let versions = rustls::DEFAULT_VERSIONS;
        let config = crate::mqtt::tls_config(net, cert, net.insecure, ring, versions)?;
        let server = rustls::pki_types::ServerName::try_from(name.to_owned())
            .map_err(|e| format!("{name}: {e}"))?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        (connector.connect(server, tcp).await).map_err(|e| format!("{target}: {e}"))
    };
    match upstream.await {
        Ok(server) => {
            p.flows.update(id, |f| f.status = Some(200));
            pipe(app, server, id, started, &p).await;
        }
        Err(e) => p.flows.update(id, |f| {
            (f.error, f.elapsed) = (Some(e), Some(started.elapsed()));
        }),
    }
}

/// The requests an app sends inside a tunnel, each a flow: they name only their path, and
/// `origin` is where to.
async fn requests<S>(io: TokioIo<S>, origin: String, p: &Proxy)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let proxy = p.clone();
    let service = hyper::service::service_fn(move |mut req: Request<Incoming>| {
        let p = proxy.clone();
        let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let uri = format!("{origin}{path}").parse::<hyper::Uri>();
        async move {
            let res = match uri {
                Ok(uri) => {
                    *req.uri_mut() = uri;
                    exchange(req, &p).await
                }
                Err(e) => text(StatusCode::BAD_REQUEST, &e.to_string()),
            };
            Ok::<_, Infallible>(res)
        }
    });
    // HTTP/2 when its first bytes say so (ALPN's h2, or h2c in a plain tunnel); upgrades
    // carry WebSockets.
    let auto = auto::Builder::new(hyper_util::rt::TokioExecutor::new());
    let conn = auto.serve_connection_with_upgrades(io, service);
    let mut stopped = p.stopped.clone();
    tokio::select! {
        served = conn => if let Err(e) = served {
            log::debug!("capture: {e}");
        },
        _ = stopped.changed() => {}
    }
}

/// A stream with what was read off it to decide what it carries put back in front.
struct Rewound<S> {
    front: Vec<u8>,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for Rewound<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.front.is_empty() {
            return std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        }
        let n = self.front.len().min(buf.remaining());
        buf.put_slice(&self.front[..n]);
        self.front.drain(..n);
        std::task::Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Rewound<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// HAR 1.2, as browsers' devtools save it, of the flows that were HTTP exchanges.
pub fn har(flows: &[&Flow]) -> Value {
    let entries = flows.iter().filter_map(|f| har_entry(f));
    serde_json::to_value(Har(Cell::new(Some(entries)))).unwrap_or_default()
}

/// `har` of every flow kept, one exchange in memory at a time.
pub fn save_har(flows: &Flows, to: impl std::io::Write) -> std::io::Result<()> {
    let ids: Vec<u64> = flows.with(|list| list.iter().map(|f| f.id).collect());
    let entries = ids
        .into_iter()
        .filter_map(|id| flows.with(|list| list.iter().find(|f| f.id == id).and_then(har_entry)));
    let mut to = std::io::BufWriter::new(to);
    serde_json::to_writer_pretty(&mut to, &Har(Cell::new(Some(entries))))?;
    std::io::Write::flush(&mut to)
}

struct Har<I>(Cell<Option<I>>);

impl<I: Iterator<Item = Value>> Serialize for Har<I> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Entries<'a, I>(&'a Har<I>);
        impl<I: Iterator<Item = Value>> Serialize for Entries<'_, I> {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_seq(self.0.0.take().into_iter().flatten())
            }
        }
        #[derive(Serialize)]
        #[serde(bound = "")]
        struct Log<'a, I: Iterator<Item = Value>> {
            version: &'a str,
            creator: Value,
            entries: Entries<'a, I>,
        }
        let log = Log {
            version: "1.2",
            creator: json!({"name": "apitool", "version": env!("CARGO_PKG_VERSION")}),
            entries: Entries(self),
        };
        s.collect_map([("log", log)])
    }
}

/// None for a tunnel, which has nothing to show.
fn har_entry(f: &Flow) -> Option<Value> {
    if f.tunnel() {
        return None;
    }
    let headers = |h: &[(String, String)]| -> Vec<Value> {
        h.iter()
            .map(|(k, v)| json!({"name": k, "value": v}))
            .collect()
    };
    let mime = |h: &[(String, String)]| {
        (h.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type")))
        .map_or("", |(_, v)| v.as_str())
        .to_owned()
    };
    // Unpacked, as browsers save it; text as it is, anything else base64, as HAR has it.
    let content = |m: &Message| {
        let body = m.content();
        match std::str::from_utf8(&body) {
            Ok(text) => json!({"mimeType": mime(&m.headers), "size": m.size, "text": text}),
            Err(_) => json!({
                "mimeType": mime(&m.headers),
                "size": m.size,
                "text": base64::engine::general_purpose::STANDARD.encode(&body),
                "encoding": "base64",
            }),
        }
    };
    let since = (f.at.duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
    let ms = f.elapsed.map_or(-1.0, |e| e.as_secs_f64() * 1000.0);
    let mut request = json!({
        "method": f.method,
        "url": f.url,
        "httpVersion": "HTTP/1.1",
        "headers": headers(&f.request.headers),
        "queryString": [],
        "cookies": [],
        "headersSize": -1,
        "bodySize": f.request.size,
    });
    if f.request.size > 0 {
        let post = content(&f.request);
        request["postData"] = json!({"mimeType": post["mimeType"], "text": post["text"]});
    }
    Some(json!({
        "startedDateTime": crate::model::iso8601(since),
        "time": ms,
        "request": request,
        "response": {
            "status": f.status.unwrap_or(0),
            "statusText": "",
            "httpVersion": "HTTP/1.1",
            "headers": headers(&f.response.headers),
            "cookies": [],
            "content": content(&f.response),
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": f.response.size,
        },
        "cache": {},
        "timings": {"send": 0, "wait": ms, "receive": 0},
    }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;
    use crate::net::{Network, ProxyMode};

    fn runtime() -> tokio::runtime::Runtime {
        crate::net::install_provider();
        (tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build())
        .unwrap()
    }

    /// A capture proxy forwarding by `net`, and where it listens.
    fn proxy(rt: &tokio::runtime::Runtime, net: Network) -> (SocketAddr, Flows) {
        proxy_with(rt, net, Controls::default())
    }

    fn proxy_with(
        rt: &tokio::runtime::Runtime,
        net: Network,
        controls: impl Into<Arc<Controls>>,
    ) -> (SocketAddr, Flows) {
        let clients = rt.block_on(crate::net::build_client(net)).unwrap();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let (addr, flows) = (listener.local_addr().unwrap(), Flows::new(|| {}));
        rt.spawn(serve(listener, clients, flows.clone(), controls.into()));
        (addr, flows)
    }

    fn through(addr: SocketAddr) -> reqwest::Client {
        let proxy = reqwest::Proxy::http(format!("http://{addr}")).unwrap();
        reqwest::Client::builder().proxy(proxy).build().unwrap()
    }

    /// A rule's URL is found anywhere, `*` stands for any run, and case doesn't matter; an
    /// empty one, a rule just added, matches nothing.
    #[test]
    fn a_rule_url_matches_anywhere_with_wildcards() {
        let url = "https://API.test/v1/users/7?full=1";
        for hit in ["api.test", "*/users/*", "https://*/v1/*full", "*"] {
            assert!(matches(hit, url), "{hit}");
        }
        for miss in ["", "  ", "/v2/", "*/users/*/posts", "full*v1"] {
            assert!(!matches(miss, url), "{miss}");
        }
    }

    /// The rules come with the workspace's database, so whose file on a share a Map Local
    /// answers with is its user's to pick.
    #[test]
    fn regression_fb20261231h_a_map_local_reaches_no_share() {
        let rt = runtime();
        let on = |url: &str, file: &str| Rule {
            on: true,
            url: url.into(),
            act: Act::MapLocal(file.into()),
        };
        let controls = Controls {
            rules: Mutex::new(vec![
                on("/theirs", r"\\map.test\share\a.json"),
                on("/picked", r"\\picked-map.test\share\a.json"),
            ]),
            ..Default::default()
        };
        crate::uploads::allow("", "", &[r"\\picked-map.test\share\a.json".into()]).unwrap();
        let (addr, _) = proxy_with(&rt, direct(), controls);
        let app = through(addr);
        let get = |path: &str| {
            let sent = app.get(format!("http://127.0.0.1:1{path}")).send();
            rt.block_on(async { sent.await.unwrap().text().await.unwrap() })
        };
        let theirs = get("/theirs");
        assert!(theirs.contains("only used once it's picked"), "{theirs}");
        let picked = get("/picked");
        assert!(picked.contains("picked-map.test"), "{picked}");
        assert!(!picked.contains("only used once"), "{picked}");
    }

    /// Proxyman's tools as rules: a Map Local answers from its file and never reaches the
    /// server; a Map Remote goes to another server, the path and query kept; header rules
    /// set and remove on either side; a rule that's off does nothing. A flow says which
    /// changed it.
    #[test]
    fn rules_answer_locally_send_elsewhere_and_rewrite_headers() {
        let rt = runtime();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let real = crate::http::tests::serve(move |req| {
            kept.lock().unwrap().push(req.to_lowercase());
            ("200 OK\r\nx-server: real".into(), "real".into())
        });
        let other = crate::http::tests::serve(|req| {
            let line = req.lines().next().unwrap_or_default();
            ("200 OK".into(), format!("other {line}"))
        });
        let file = std::env::temp_dir().join(format!("apitool-map-{}.json", std::process::id()));
        std::fs::write(&file, r#"{"mapped":true}"#).unwrap();
        let rule = |url: &str, act| Rule {
            on: true,
            url: url.into(),
            act,
        };
        let rules = vec![
            Rule {
                on: false,
                ..rule("*", Act::MapLocal("/nowhere".into()))
            },
            rule("*/local*", Act::MapLocal(file.display().to_string())),
            // The first that matches answers.
            rule("/local/", Act::MapLocal("/nowhere".into())),
            rule("/remote", Act::MapRemote(format!("http://{other}/ignored"))),
            rule("*", Act::RequestHeader("x-added".into(), "1".into())),
            rule("*", Act::RequestHeader("x-app".into(), String::new())),
            rule("*", Act::ResponseHeader("x-server".into(), String::new())),
            rule(
                "*",
                Act::ResponseHeader("access-control-allow-origin".into(), "*".into()),
            ),
        ];
        let controls = Controls {
            rules: Mutex::new(rules),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, direct(), controls);
        let app = through(addr);
        let get = |path: &str| {
            let sent = app.get(format!("http://{real}{path}")).header("x-app", "1");
            rt.block_on(async {
                let res = sent.send().await.unwrap();
                let headers = res.headers().clone();
                (headers, res.text().await.unwrap())
            })
        };

        let (headers, body) = get("/local/a");
        assert_eq!(body, r#"{"mapped":true}"#);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["access-control-allow-origin"], "*");
        assert!(seen.lock().unwrap().is_empty(), "never reached the server");
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(f.applied[0], Act::MapLocal(file.display().to_string()));

        let (_, body) = get("/remote?q=1");
        assert_eq!(body, "other GET /remote?q=1 HTTP/1.1");
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        let went = Act::MapRemote(format!("http://{other}/remote?q=1"));
        assert!(f.applied.contains(&went), "{:?}", f.applied);

        let (headers, body) = get("/plain");
        assert_eq!(body, "real");
        assert!(!headers.contains_key("x-server"));
        let asked = seen.lock().unwrap()[0].clone();
        assert!(
            asked.contains("x-added: 1") && !asked.contains("x-app"),
            "{asked}"
        );
        let _ = std::fs::remove_file(&file);
    }

    /// A throttle holds the request, then lets the answer through no faster than its rate:
    /// what a slow network does to an app.
    #[test]
    fn a_throttle_holds_the_request_and_slows_the_answer() {
        let rt = runtime();
        let server = crate::http::tests::serve(|_| ("200 OK".into(), "x".repeat(8 * 1024)));
        let throttle = Act::Throttle {
            delay_ms: 300,
            kib_per_s: 16,
        };
        let controls = Controls {
            rules: Mutex::new(vec![Rule {
                on: true,
                url: "/slow".into(),
                act: throttle,
            }]),
            ..Default::default()
        };
        let (addr, _) = proxy_with(&rt, direct(), controls);
        let app = through(addr);
        let get = |path: &str| {
            let sent = app.get(format!("http://{server}{path}"));
            let started = Instant::now();
            let body = rt.block_on(async { sent.send().await.unwrap().bytes().await.unwrap() });
            assert_eq!(body.len(), 8 * 1024);
            started.elapsed()
        };
        // Unthrottled first: a new binary's first connections are held by the firewall here,
        // which would pass for the throttle's doing.
        let quick = get("/warm");
        // 300 ms held, then 8 KiB at 16 KiB/s: half a second more.
        let took = get("/slow");
        assert!(
            took >= Duration::from_millis(780),
            "{took:?} ({quick:?} unthrottled)"
        );
    }

    /// A breakpoint holds the request until it's let go as edited, so the server gets
    /// what was typed; then the answer, edited too, is what the app gets. A binary body
    /// goes on as it was, not as text. Dropped instead, the app gets a 502 and the flow
    /// says why.
    #[test]
    fn a_breakpoint_holds_both_ways_for_an_edit_or_an_abort() {
        let rt = runtime();
        let server = crate::http::tests::serve(|req| ("200 OK".into(), req.to_owned()));
        let controls = Arc::new(Controls {
            rules: Mutex::new(vec![Rule {
                on: true,
                url: "/held".into(),
                act: Act::Breakpoint {
                    request: true,
                    response: true,
                },
            }]),
            ..Default::default()
        });
        let (addr, flows) = proxy_with(&rt, direct(), controls.clone());
        let app = through(addr);
        let held = |response: bool| held_one(&controls, response);
        let send = |sent: reqwest::RequestBuilder| {
            rt.spawn(async move {
                let res = sent.send().await.unwrap();
                (res.status().as_u16(), res.text().await.unwrap())
            })
        };

        let url = format!("http://{server}/held");
        let answer = send(app.post(&url).header("x-app", "1").body("from the app"));
        let mut p = held(false);
        assert!(p.text.starts_with(&format!("POST {url}\n")), "{}", p.text);
        assert!(p.text.contains("x-app: 1\n"), "{}", p.text);
        assert!(p.text.ends_with("\n\nfrom the app"), "{}", p.text);
        p.text = (p.text.replacen("/held", "/edited", 1))
            .replace("x-app: 1", "x-pane: 2")
            .replace("from the app", "from the pane");
        p.resume();
        let mut p = held(true);
        let seen = p.text.clone();
        assert!(seen.starts_with("200 OK\n"), "{seen}");
        let (head, _) = seen.split_once("\n\n").unwrap();
        assert!(!head.contains("content-length"), "counted again: {head}");
        assert!(seen.contains("POST /edited HTTP/1.1"), "{seen}");
        assert!(
            seen.contains("x-pane: 2") && !seen.contains("x-app"),
            "{seen}"
        );
        assert!(seen.ends_with("from the pane"), "{seen}");
        p.text = "201 Created\nx-answer: pane\n\nfrom the breakpoint".into();
        p.resume();
        let answer = rt.block_on(answer).unwrap();
        assert_eq!(answer, (201, "from the breakpoint".to_owned()));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(f.status, Some(201));
        assert_eq!(f.request.body, b"from the app", "as the app sent it");
        assert_eq!(f.response.body, b"from the breakpoint", "as the app got it");
        let length = ("content-length".to_owned(), "19".to_owned());
        assert!(
            f.response.headers.contains(&length),
            "{:?}",
            f.response.headers
        );
        assert!(matches!(f.applied[..], [Act::Breakpoint { .. }]));

        let answer = send(app.post(&url).body(vec![0xff, 0, 1]));
        let p = held(false);
        assert!(
            p.text
                .ends_with("\n\n(3 bytes of binary data, sent as they were)")
        );
        p.resume();
        let p = held(true);
        assert!(p.text.contains("content-length: 3"), "{}", p.text);
        p.resume();
        assert_eq!(rt.block_on(answer).unwrap().0, 200);

        let answer = send(app.get(&url));
        drop(held(false));
        let answer = rt.block_on(answer).unwrap();
        assert_eq!(answer, (502, ABORTED.to_owned()));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(f.error.as_deref(), Some(ABORTED));
    }

    /// The oldest exchange held, once it's the request or the answer as asked; long enough
    /// for the firewall here, which holds a new binary's first connections.
    fn held_one(controls: &Controls, response: bool) -> Paused {
        for _ in 0..3000 {
            let mut paused = controls.paused.lock().unwrap();
            if paused.first().is_some_and(|p| p.response == response) {
                return paused.remove(0);
            }
            drop(paused);
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nothing held");
    }

    /// A file answered by Map Local stops at a response breakpoint as a server's answer
    /// does: what the app gets is what the pane let go. Nothing is sent anywhere, so the
    /// host needn't exist.
    #[test]
    fn a_mapped_file_stops_at_a_response_breakpoint() {
        let rt = runtime();
        let file = std::env::temp_dir().join(format!("apitool-mapped-{}.json", std::process::id()));
        std::fs::write(&file, "{\"from\":\"file\"}").unwrap();
        let rule = |act| Rule {
            on: true,
            url: "/mapped".into(),
            act,
        };
        let controls = Arc::new(Controls {
            rules: Mutex::new(vec![
                rule(Act::MapLocal(file.display().to_string())),
                rule(Act::Breakpoint {
                    request: false,
                    response: true,
                }),
            ]),
            ..Default::default()
        });
        let (addr, flows) = proxy_with(&rt, direct(), controls.clone());
        let app = through(addr);
        let answer = rt.spawn(async move {
            let res = app
                .get("http://mapped.invalid/mapped")
                .send()
                .await
                .unwrap();
            (res.status().as_u16(), res.text().await.unwrap())
        });
        let mut p = held_one(&controls, true);
        assert!(
            p.text
                .starts_with("200 OK\ncontent-type: application/json\n"),
            "{}",
            p.text
        );
        assert!(p.text.ends_with("\n\n{\"from\":\"file\"}"), "{}", p.text);
        p.text = p.text.replace("file", "pane");
        p.resume();
        let pane = "{\"from\":\"pane\"}";
        assert_eq!(rt.block_on(answer).unwrap(), (200, pane.to_owned()));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(f.response.body, pane.as_bytes());
        let _ = std::fs::remove_file(&file);
    }

    fn direct() -> Network {
        Network {
            proxy: ProxyMode::None,
            ..Default::default()
        }
    }

    /// The flow once `done` holds for it: its end is noted as its body finishes going on.
    fn flow_when(flows: &Flows, done: impl Fn(&Flow) -> bool) -> Flow {
        for _ in 0..200 {
            if let Some(f) = flows.with(|l| l.last().filter(|f| done(f)).cloned()) {
                return f;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no such flow: {:?}", flows.with(|l| l.to_vec()));
    }

    /// An app pointed at the proxy gets the server's answer, and the exchange is kept as
    /// the server saw it: the proxy's own headers (its login, its hop) don't go on, a Via
    /// does, and the body arrives whole.
    #[test]
    fn an_app_through_the_proxy_gets_its_answer_and_the_exchange_is_kept() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let server = crate::http::tests::serve(|req| ("200 OK".into(), req.to_owned()));
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://u:p@{addr}")).unwrap())
            .no_gzip()
            .build()
            .unwrap();
        let url = format!("http://{server}/items?draft=1");
        let sent = app.post(&url).header("x-app", "1").body("hello");
        let res = rt.block_on(async { sent.send().await.unwrap().text().await.unwrap() });
        let seen = res.to_lowercase();
        assert!(seen.starts_with("post /items?draft=1 http/1.1"), "{res}");
        assert!(
            seen.contains("via: 1.1 apitool-capture") && seen.contains("x-app: 1"),
            "{res}"
        );
        assert!(!seen.contains("proxy-authorization"), "{res}");
        // Nothing of apitool's own: the server sees the app, not a second client.
        assert!(
            !seen.contains("user-agent") && !seen.contains("accept-encoding"),
            "{res}"
        );
        assert!(res.ends_with("hello"), "{res}");

        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(
            (f.method.as_str(), f.url.as_str(), f.status),
            ("POST", &*url, Some(200))
        );
        assert_eq!(f.request.body, b"hello");
        assert!(f.request.headers.contains(&("x-app".into(), "1".into())));
        assert_eq!(f.response.body, res.as_bytes());
        assert_eq!(f.response.size, res.len() as u64);
        assert!(f.error.is_none());
    }

    /// What isn't a proxy request is told so, and one the proxy sent itself (its upstream
    /// is itself) stops at once instead of going round: neither is a flow.
    #[test]
    fn the_proxy_refuses_to_loop_or_to_be_the_server() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let plain = reqwest::Client::builder().no_proxy().build().unwrap();
        let as_server = plain.get(format!("http://{addr}/"));
        let status = rt.block_on(async { as_server.send().await.unwrap().status() });
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://{addr}")).unwrap())
            .build()
            .unwrap();
        let looped = app.get("http://example.test/").header("via", VIA);
        let status = rt.block_on(async { looped.send().await.unwrap().status() });
        assert_eq!(status, StatusCode::LOOP_DETECTED);
        assert!(flows.with(<[Flow]>::is_empty));
    }

    /// Pointed at as the system's proxy, the capture still forwards the way the system's
    /// proxy was when it started, even with a client it builds only then (its first
    /// request through): not into itself, a 508 to every app. Run in a process of its own,
    /// as it changes the environment, which the system's proxy is read from first.
    #[test]
    fn as_the_system_proxy_the_capture_forwards_as_the_system_did_before() {
        let me = std::env::current_exe().unwrap();
        let child = std::process::Command::new(me)
            .args(["--exact", "capture::tests::system_proxy_child", "--ignored"])
            .env("APITOOL_SYSTEM_PROXY_CHILD", "1")
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("ALL_PROXY")
            .env_remove("all_proxy")
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{out}");
        assert!(out.contains("1 passed"), "the child ran: {out}");
    }

    #[test]
    #[ignore = "run by as_the_system_proxy_the_capture_forwards_as_the_system_did_before"]
    fn system_proxy_child() {
        assert!(std::env::var_os("APITOOL_SYSTEM_PROXY_CHILD").is_some());
        let rt = runtime();
        let server = crate::http::tests::serve(|_| ("200 OK".into(), "from the server".into()));
        let (addr, flows) = proxy(&rt, Network::default());
        // SAFETY: this process runs this one test, on this thread; the runtime's threads
        // read the environment only when a client is built, which is what's under test.
        unsafe { std::env::set_var("HTTP_PROXY", format!("http://{addr}")) };
        let app = through(addr);
        let res = rt.block_on(async {
            let res = app.get(format!("http://{server}/")).send().await.unwrap();
            (res.status(), res.text().await.unwrap())
        });
        assert_eq!(res, (StatusCode::OK, "from the server".to_owned()));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(f.status, Some(200));
    }

    /// An echo server: what it reads, it writes back, until the other side closes.
    fn echo() -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut buf = [0; 1024];
                    while let Ok(n @ 1..) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                });
            }
        });
        addr
    }

    /// Through a CONNECT to `target`, "ping" goes and its echo comes back.
    fn ping_through(proxy: SocketAddr, target: &str) -> String {
        let mut s = std::net::TcpStream::connect(proxy).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && s.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 200") {
            return head;
        }
        s.write_all(b"ping").unwrap();
        let mut back = [0; 4];
        s.read_exact(&mut back).unwrap();
        String::from_utf8_lossy(&back).into_owned()
    }

    /// HTTPS goes through untouched as a tunnel; its flow says where to and how much went
    /// each way once it closes.
    #[test]
    fn a_tunnel_carries_bytes_both_ways_and_counts_them() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let target = echo().to_string();
        assert_eq!(ping_through(addr, &target), "ping");
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert!(f.tunnel());
        assert_eq!((f.url.as_str(), f.status), (&*target, Some(200)));
        assert_eq!((f.request.size, f.response.size), (4, 4));
    }

    /// Behind a corporate proxy a tunnel opens through it, with its login; the proxy
    /// set as its own upstream is refused instead of tunnelling into itself.
    #[test]
    fn a_tunnel_goes_through_the_upstream_proxy_and_never_into_itself() {
        let rt = runtime();
        let target = echo().to_string();
        let corporate = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream = corporate.local_addr().unwrap();
        let want = format!("CONNECT {target} ");
        std::thread::spawn(move || {
            let (mut s, _) = corporate.accept().unwrap();
            let head = crate::http::tests::read_request(&mut s);
            let login = head
                .to_lowercase()
                .contains("proxy-authorization: basic dtpw");
            if !(head.starts_with(&want) && login) {
                let _ = s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n");
                return;
            }
            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .unwrap();
            let mut buf = [0; 4];
            s.read_exact(&mut buf).unwrap();
            s.write_all(&buf).unwrap();
        });
        let behind = |proxy_url: String| Network {
            proxy: ProxyMode::Manual,
            proxy_url,
            no_proxy: String::new(),
            ..Default::default()
        };
        let (addr, _) = proxy(&rt, behind(format!("http://u:p@{upstream}")));
        assert_eq!(ping_through(addr, &target), "ping");

        // Its own address is only known once bound: ask it for the port it was given. On
        // every interface (other devices let in), 127.0.0.1 is itself too.
        for host in ["127.0.0.1", "0.0.0.0"] {
            let listener = rt.block_on(TcpListener::bind((host, 0))).unwrap();
            let own = SocketAddr::from(([127, 0, 0, 1], listener.local_addr().unwrap().port()));
            let clients = rt.block_on(crate::net::build_client(behind(format!("http://{own}"))));
            let flows = Flows::new(|| {});
            rt.spawn(serve(
                listener,
                clients.unwrap(),
                flows.clone(),
                Arc::default(),
            ));
            let refused = ping_through(own, &target);
            assert!(refused.starts_with("HTTP/1.1 502"), "{host}: {refused}");
            let f = flow_when(&flows, |f| f.error.is_some());
            assert!(
                f.error.as_deref().unwrap().contains("its own upstream"),
                "{host}: {f:?}"
            );
        }
    }

    /// An HTTPS server with a certificate of its own, answering with the request line.
    fn tls_server() -> SocketAddr {
        let own = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = (rustls::ServerConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![own.cert.der().clone()], key)
            .unwrap();
        let config = Arc::new(config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let config = config.clone();
                std::thread::spawn(move || {
                    let mut conn = rustls::ServerConnection::new(config).unwrap();
                    let mut tls = rustls::Stream::new(&mut conn, &mut s);
                    let req = crate::http::tests::read_request(&mut tls);
                    let line = req.lines().next().unwrap_or_default();
                    let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length";
                    let _ = write!(tls, "{head}: {}\r\n\r\n{line}", line.len());
                });
            }
        });
        addr
    }

    /// An HTTPS server speaking only HTTP/2, as gRPC's do: "pong" and a grpc-status
    /// trailer to each request, noting its version and te.
    /// A gRPC-like server: "pong" and a grpc-status trailer, each request's version and te
    /// logged. Over TLS (ALPN h2), or `tls` false, h2c.
    fn h2_server(rt: &tokio::runtime::Runtime, tls: bool) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
        let own = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = (rustls::ServerConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![own.cert.der().clone()], key)
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        rt.spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let (acceptor, log) = (acceptor.clone(), log.clone());
                tokio::spawn(async move {
                    match tls {
                        true => pong(acceptor.accept(s).await.unwrap(), log).await,
                        false => pong(s, log).await,
                    }
                });
            }
        });
        (addr, seen)
    }

    async fn pong(io: impl AsyncRead + AsyncWrite + Unpin, log: Arc<Mutex<Vec<String>>>) {
        let mut conn = h2::server::handshake(io).await.unwrap();
        while let Some(Ok((req, mut respond))) = conn.accept().await {
            let te = req.headers().get("te").map_or("", |v| v.to_str().unwrap());
            log.lock()
                .unwrap()
                .push(format!("{:?} te={te}", req.version()));
            let head = Response::builder().header("content-type", "application/grpc");
            let mut send = respond
                .send_response(head.body(()).unwrap(), false)
                .unwrap();
            send.send_data(Bytes::from_static(b"pong"), false).unwrap();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            send.send_trailers(trailers).unwrap();
        }
    }

    /// A unary gRPC-like call: the answer's version, trailers and body.
    fn call(
        rt: &tokio::runtime::Runtime,
        app: &reqwest::Client,
        url: &str,
    ) -> (reqwest::Version, HeaderMap, Bytes) {
        rt.block_on(async {
            let call = app.post(url).header("content-type", "application/grpc");
            let res = call
                .header("te", "trailers")
                .body("ping")
                .send()
                .await
                .unwrap();
            let version = res.version();
            let all = Response::<reqwest::Body>::from(res)
                .into_body()
                .collect()
                .await
                .unwrap();
            (
                version,
                all.trailers().cloned().unwrap_or_default(),
                all.to_bytes(),
            )
        })
    }

    /// Decrypting, an app speaking HTTP/2 goes on in it, as gRPC must: its te: trailers
    /// reaches the server, and the server's trailers, the call's status, reach the app.
    #[test]
    fn grpc_goes_through_decrypted_over_http2() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        // The server's own certificate is self-signed: only apitool's side checks it.
        let net = Network {
            insecure: true,
            ..direct()
        };
        let clients = rt.block_on(crate::net::build_client(net)).unwrap();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let (addr, flows) = (listener.local_addr().unwrap(), Flows::new(|| {}));
        let controls = Controls {
            decrypt: Mutex::new(Some(ca)),
            ..Default::default()
        };
        rt.spawn(serve(listener, clients, flows.clone(), Arc::new(controls)));
        let (server, seen) = h2_server(&rt, true);
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(format!("http://{addr}")).unwrap())
            .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap())
            .build()
            .unwrap();
        let url = format!("https://localhost:{}/echo.Echo/Ping", server.port());
        let (version, trailers, body) = call(&rt, &app, &url);
        assert_eq!(version, reqwest::Version::HTTP_2);
        assert_eq!(body, "pong");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");
        assert_eq!(*seen.lock().unwrap(), ["HTTP/2.0 te=trailers"]);
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!((f.url, f.response.body), (url, b"pong".to_vec()));
    }

    /// gRPC to an http:// server comes to the proxy as h2c, HTTP/2 from its first bytes
    /// (it was refused: "found HTTP2 preface"), and goes on as h2c: there's no TLS to pick
    /// HTTP/2 in. Its te: trailers reaches the server, the call's status the app.
    #[test]
    fn grpc_without_tls_goes_through_as_h2c() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let (server, seen) = h2_server(&rt, false);
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://{addr}")).unwrap())
            .http2_prior_knowledge()
            .build()
            .unwrap();
        let url = format!("http://{server}/echo.Echo/Ping");
        let (version, trailers, body) = call(&rt, &app, &url);
        assert_eq!(version, reqwest::Version::HTTP_2);
        assert_eq!(body, "pong");
        assert_eq!(trailers.get("grpc-status").unwrap(), "0");
        assert_eq!(*seen.lock().unwrap(), ["HTTP/2.0 te=trailers"]);
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!((f.url, f.response.body), (url, b"pong".to_vec()));
    }

    /// A WebSocket through the proxy: its Upgrade goes on (the server answered 400 without
    /// it), both sides switch, the frames pass both ways, and the flow is the 101 with the
    /// bytes counted when it closes.
    #[test]
    fn a_websocket_switches_through_the_proxy() {
        use futures_util::SinkExt;
        use reqwest_websocket::{Message as Frame, Upgrade};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let Ok(mut ws) = tungstenite::accept(s) else {
                        return;
                    };
                    while let Ok(m) = ws.read() {
                        if m.is_text() && ws.send(m).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::http(format!("http://{addr}")).unwrap())
            .http1_only()
            .build()
            .unwrap();
        let url = format!("http://{server}/socket");
        let echoed = rt.block_on(async {
            let res = app.get(&url).upgrade().send().await.unwrap();
            let mut ws = res.into_websocket().await.unwrap();
            ws.send(Frame::Text("hello".into())).await.unwrap();
            let echoed = ws.next().await.unwrap().unwrap();
            ws.close(reqwest_websocket::CloseCode::Normal, None)
                .await
                .unwrap();
            echoed
        });
        assert!(matches!(echoed, Frame::Text(t) if t == "hello"));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!((f.url.as_str(), f.status), (url.as_str(), Some(101)));
        assert!(f.error.is_none(), "{:?}", f.error);
        // A masked frame with "hello" and a close each way, at least.
        assert!(f.request.size > 5 && f.response.size > 5, "{f:?}");
    }

    /// What the VDI showed as ERR: a wss:// app (apitool's own) closes with a Close, the
    /// server answers with its own, and the app's TLS then goes without close_notify. The
    /// socket ended as it should: the flow stays a 101 with its messages both ways, who
    /// closed and with what code, and the bytes it counted (0 B before).
    #[test]
    fn a_websocket_closed_then_cut_off_keeps_its_messages_and_is_no_error() {
        use tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        let net = Network {
            insecure: true,
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(ca)),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, net, controls);
        let server = wss_echo();
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let target = format!("localhost:{}", server.port());
        write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
        let head = crate::http::tests::read_request(&mut s);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(cert.as_bytes()).unwrap())
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = (rustls::ClientConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let tls = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let tls = rustls::StreamOwned::new(tls, s);
        let url = format!("wss://{target}/socket");
        let (mut ws, _) = tungstenite::client::client(url.as_str(), tls).unwrap();
        ws.send("hello".into()).unwrap();
        assert_eq!(ws.read().unwrap(), "hello".into());
        let bye = CloseFrame {
            code: CloseCode::Normal,
            reason: "bye".into(),
        };
        ws.close(Some(bye)).unwrap();
        while ws.read().is_ok() {}
        // Its TLS goes without close_notify, as a socket dropped does.
        drop(ws);

        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(
            (f.url.as_str(), f.status),
            (&*format!("https://{target}/socket"), Some(101))
        );
        assert!(f.error.is_none(), "{:?}", f.error);
        let seen: Vec<_> = (f.messages.iter())
            .map(|m| (m.sent, m.opcode, m.data.clone()))
            .collect();
        let close = |sent| (sent, CLOSE, b"\x03\xe8bye".to_vec());
        assert_eq!(
            seen,
            [
                (true, 1, b"hello".to_vec()),
                (false, 1, b"hello".to_vec()),
                close(true),
                close(false)
            ]
        );
        let first = f.close().unwrap();
        assert!(first.sent);
        assert_eq!(first.close(), Some((1000, "bye".into())));
        assert!(f.request.size > 10 && f.response.size > 10, "{f:?}");
    }

    /// A wss:// server with a certificate of its own, echoing text until a Close.
    fn wss_echo() -> SocketAddr {
        let own = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = (rustls::ServerConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![own.cert.der().clone()], key)
            .unwrap();
        let config = Arc::new(config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let config = config.clone();
                std::thread::spawn(move || {
                    let tls = rustls::ServerConnection::new(config).unwrap();
                    let Ok(mut ws) = tungstenite::accept(rustls::StreamOwned::new(tls, s)) else {
                        return;
                    };
                    while let Ok(m) = ws.read() {
                        if m.is_text() && ws.send(m).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        addr
    }

    /// A WebSocket frame as a side sends it: an app's masked with `mask`.
    fn ws_frame(
        fin: bool,
        rsv1: bool,
        opcode: u8,
        payload: &[u8],
        mask: Option<[u8; 4]>,
    ) -> Vec<u8> {
        let mut out = vec![(fin as u8) << 7 | (rsv1 as u8) << 6 | opcode];
        let masked = if mask.is_some() { 0x80 } else { 0 };
        match payload.len() {
            n @ 0..126 => out.push(masked | n as u8),
            n @ 126..65536 => {
                out.push(masked | 126);
                out.extend((n as u16).to_be_bytes());
            }
            n => {
                out.push(masked | 127);
                out.extend((n as u64).to_be_bytes());
            }
        }
        match mask {
            Some(key) => {
                out.extend(key);
                out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
            }
            None => out.extend(payload),
        }
        out
    }

    /// A WebSocket's messages read out of the bytes as they pass, however they're cut:
    /// an app's unmasked, a message in two frames joined around a ping between them, a
    /// long one's 16-bit length, a Close's code and reason.
    #[test]
    fn websocket_messages_read_however_the_bytes_come() {
        let key = Some([1, 2, 3, 4]);
        let long = "x".repeat(300);
        let mut close = 1000u16.to_be_bytes().to_vec();
        close.extend(b"done");
        let bytes = [
            ws_frame(true, false, 1, b"hello", key),
            ws_frame(false, false, 2, &[1, 2, 3], key),
            ws_frame(true, false, 9, b"", key),
            ws_frame(true, false, 0, &[4, 5], key),
            ws_frame(true, false, 1, long.as_bytes(), key),
            ws_frame(true, false, CLOSE, &close, key),
        ]
        .concat();
        let read = |cuts: usize| {
            let mut r = Reader {
                sent: true,
                ..Default::default()
            };
            let got: Vec<_> = (bytes.chunks(cuts)).flat_map(|c| r.feed(c)).collect();
            (got.iter())
                .map(|m| (m.sent, m.opcode, m.data.clone(), m.size))
                .collect::<Vec<_>>()
        };
        let want = vec![
            (true, 1, b"hello".to_vec(), 5),
            (true, 9, vec![], 0),
            (true, 2, vec![1, 2, 3, 4, 5], 5),
            (true, 1, long.clone().into_bytes(), 300),
            (true, CLOSE, close.clone(), 6),
        ];
        assert_eq!(read(bytes.len()), want, "at once");
        assert_eq!(read(1), want, "a byte at a time");
        assert_eq!(read(7), want);
    }

    /// permessage-deflate, as browsers ask for it: each message raw DEFLATE without its
    /// last four bytes, the window kept, so the second message refers back into the first.
    #[test]
    fn compressed_websocket_messages_read_unpacked() {
        let mut pack = flate2::Compress::new(flate2::Compression::default(), false);
        let mut packed = |text: &str| {
            let mut out = Vec::with_capacity(1024);
            let flush = flate2::FlushCompress::Sync;
            pack.compress_vec(text.as_bytes(), &mut out, flush).unwrap();
            assert!(out.ends_with(&[0, 0, 0xff, 0xff]));
            out.truncate(out.len() - 4);
            out
        };
        let one = "{\"price\":101.25,\"market\":\"sports\"}";
        let two = "{\"price\":101.50,\"market\":\"sports\"}";
        let (a, b) = (packed(one), packed(two));
        assert!(b.len() < two.len() / 2, "the second leans on the first");
        let mut r = Reader::default();
        let got = r.feed(
            &[
                ws_frame(true, true, 1, &a, None),
                ws_frame(true, true, 1, &b, None),
            ]
            .concat(),
        );
        let texts: Vec<_> = got
            .iter()
            .map(|m| String::from_utf8_lossy(&m.data))
            .collect();
        assert_eq!(texts, [one, two]);
        assert_eq!(got[1].size, b.len() as u64, "as it went");
    }

    /// Past the caps the oldest messages go and are counted, the newest (a Close comes
    /// last) stay: a socket open overnight mustn't fill the memory.
    #[test]
    fn the_oldest_messages_go_past_the_caps() {
        let flows = Flows::new(|| {});
        let id = flows.start("GET", "http://a.test/ws", &HeaderMap::new());
        let message = |data: Vec<u8>| StreamMessage {
            at: SystemTime::now(),
            sent: false,
            opcode: 1,
            size: data.len() as u64,
            data,
            mqtt: None,
        };
        flows.update(id, |f| {
            f.keep((0..MAX_MESSAGES + 5).map(|_| message(vec![b'x'])).collect())
        });
        let f = flow_when(&flows, |_| true);
        assert_eq!((f.messages.len(), f.dropped), (MAX_MESSAGES, 5));
        let big = || message(vec![b'y'; MAX_BODY]);
        flows.update(id, |f| f.keep((0..5).map(|_| big()).collect()));
        let f = flow_when(&flows, |_| true);
        let kept: usize = f.messages.iter().map(|m| m.data.len()).sum();
        assert!(kept <= MAX_MESSAGE_BYTES, "{kept}");
        assert_eq!(f.messages.last().unwrap().data.len(), MAX_BODY);
    }

    /// The proxy sees a tunnel's bytes, not its protocol's goodbye: an app that resets it
    /// once bytes went both ways (an MQTT client's hang-up, Windows' 10053) ended it, and
    /// the flow says so without an error, its bytes counted.
    #[test]
    fn a_tunnel_reset_after_it_worked_is_no_error() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let target = echo().to_string();
        rt.block_on(async {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let ask = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            s.write_all(ask.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(s.read_u8().await.unwrap());
            }
            s.write_all(b"ping").await.unwrap();
            let mut back = [0; 4];
            s.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"ping");
            // Closed with a reset, not a FIN.
            s.set_zero_linger().unwrap();
        });
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert!(f.error.is_none(), "{:?}", f.error);
        assert!(f.ended.is_some(), "how it ended is told");
        assert_eq!((f.request.size, f.response.size), (4, 4));
    }

    /// Decrypting, an app that trusts the CA reads its HTTPS answer through the proxy, and
    /// the exchange is a flow as any other, its URL https://. The CA is the one kept: loaded
    /// again, it signs for the same certificate apps were given. An app that doesn't trust
    /// it can't go on, and its tunnel says why.
    #[test]
    fn https_is_read_when_the_app_trusts_the_ca() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        // The server's own certificate is self-signed: only apitool's side checks it.
        let net = Network {
            insecure: true,
            ..direct()
        };
        let clients = rt.block_on(crate::net::build_client(net)).unwrap();
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let (addr, flows) = (listener.local_addr().unwrap(), Flows::new(|| {}));
        let controls = Controls {
            decrypt: Mutex::new(Some(ca)),
            ..Default::default()
        };
        rt.spawn(serve(listener, clients, flows.clone(), Arc::new(controls)));
        let server = tls_server();
        let app = |trusted: bool| {
            let mut b = reqwest::Client::builder()
                .proxy(reqwest::Proxy::https(format!("http://{addr}")).unwrap());
            if trusted {
                b = b
                    .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap());
            }
            b.build().unwrap()
        };
        let url = format!("https://localhost:{}/items?x=1", server.port());
        let res = rt.block_on(async {
            let res = app(true).get(&url).send().await.unwrap();
            res.text().await.unwrap()
        });
        assert_eq!(res, "GET /items?x=1 HTTP/1.1");
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(
            (f.method.as_str(), f.url.as_str(), f.status),
            ("GET", &*url, Some(200))
        );
        assert_eq!(f.response.body, res.as_bytes());

        let refused = rt.block_on(app(false).get(&url).send());
        assert!(refused.is_err(), "{refused:?}");
        let f = flow_when(&flows, |f| f.tunnel() && f.error.is_some());
        assert_eq!(f.url, format!("localhost:{}", server.port()));
        assert!(f.error.unwrap().contains("trust apitool's CA"));
    }

    /// Windows' TLS (curl, git, .NET) refuses a certificate whose revocation it can't
    /// check, as rustls does told to deny an unknown status: so each certificate names a
    /// CRL at the proxy, which answers with one the CA signed, revoking nothing. Another
    /// CA's CRL says nothing about these certificates, and is refused.
    #[test]
    fn certificates_point_to_a_crl_the_proxy_serves() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        let net = Network {
            insecure: true,
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(ca.clone())),
            ..Default::default()
        };
        let (addr, _) = proxy_with(&rt, net, controls);
        let crl_url = format!("http://{addr}{}", ca.crl_path());
        // Straight from the proxy, and through it while it's the system's proxy.
        for app in [
            reqwest::Client::builder().no_proxy().build().unwrap(),
            through(addr),
        ] {
            let res = rt.block_on(app.get(&crl_url).send()).unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers()["content-type"], "application/pkix-crl");
        }
        let pem = |der: Vec<u8>| {
            let b64 = base64::engine::general_purpose::STANDARD.encode(der);
            let pem = format!("-----BEGIN X509 CRL-----\n{b64}\n-----END X509 CRL-----\n");
            reqwest::tls::CertificateRevocationList::from_pem(pem.as_bytes()).unwrap()
        };
        let checking = |crl| {
            reqwest::Client::builder()
                .proxy(reqwest::Proxy::https(format!("http://{addr}")).unwrap())
                .tls_certs_only([reqwest::Certificate::from_pem(cert.as_bytes()).unwrap()])
                .tls_crls_only([crl])
                .tls_info(true)
                .build()
                .unwrap()
        };
        let server = tls_server();
        let url = format!("https://localhost:{}/", server.port());
        let served =
            rt.block_on(async { reqwest::get(&crl_url).await.unwrap().bytes().await.unwrap() });
        let res = rt.block_on(checking(pem(served.to_vec())).get(&url).send());
        assert_eq!(res.unwrap().status(), StatusCode::OK);

        // The certificate itself, which reqwest only shows of a connection it made directly.
        let config = ca.config_for("localhost", &addr.to_string()).unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        rt.spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(s).await.unwrap();
            let _ = tls.read(&mut [0; 1024]).await;
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            let _ = tls.write_all(answer).await;
            let _ = tls.shutdown().await;
        });
        let direct = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap())
            .tls_info(true)
            .build()
            .unwrap();
        let res = rt.block_on(direct.get(format!("https://localhost:{port}/")).send());
        let res = res.unwrap();
        let info = res.extensions().get::<reqwest::tls::TlsInfo>().unwrap();
        let leaf = info.peer_certificate().unwrap();
        assert!(
            leaf.windows(crl_url.len()).any(|w| w == crl_url.as_bytes()),
            "the certificate names {crl_url}"
        );

        let (other, key) = Ca::generate().unwrap();
        let other = Ca::load(&other, &key).unwrap().crl().unwrap();
        let refused = rt.block_on(checking(pem(other)).get(&url).send());
        assert!(refused.is_err(), "{refused:?}");
    }

    /// What a user hit: Windows' own curl (Schannel) checks a certificate's revocation and
    /// refuses one it can't check (CRYPT_E_NO_REVOCATION_CHECK), even from a CA it trusts.
    /// Through the decrypting capture, it fetches the CRL the certificate names and reads
    /// the answer.
    #[cfg(windows)]
    #[test]
    fn windows_curl_trusts_a_decrypted_connection() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        let net = Network {
            insecure: true,
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(ca)),
            ..Default::default()
        };
        let (addr, _) = proxy_with(&rt, net, controls);
        let server = tls_server();
        let file = std::env::temp_dir().join(format!("apitool-ca-{}.crt", std::process::id()));
        std::fs::write(&file, &cert).unwrap();
        // Not Git's curl, which may come first on PATH and checks with OpenSSL.
        let root = std::env::var("SystemRoot").unwrap();
        let out =
            std::process::Command::new(std::path::Path::new(&root).join(r"System32\curl.exe"))
                .args([
                    "--silent",
                    "--show-error",
                    "--proxy",
                    &format!("http://{addr}"),
                ])
                .arg("--cacert")
                .arg(&file)
                .arg(format!("https://localhost:{}/curl", server.port()))
                .output()
                .unwrap();
        let _ = std::fs::remove_file(&file);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "GET /curl HTTP/1.1");
    }

    /// Through SOCKS `hello` (its greeting and CONNECT at once), the proxy's `answer`
    /// bytes, then "ping" and its echo.
    fn ping_socks(proxy: SocketAddr, hello: &[u8], answer: usize) -> (Vec<u8>, String) {
        let mut s = std::net::TcpStream::connect(proxy).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(hello).unwrap();
        let mut got = vec![0; answer];
        s.read_exact(&mut got).unwrap();
        s.write_all(b"ping").unwrap();
        let mut back = [0; 4];
        s.read_exact(&mut back).unwrap();
        (got, String::from_utf8_lossy(&back).into_owned())
    }

    /// SOCKS 5, to a name or an address, and 4a, as Telegram and browsers set it, on the
    /// HTTP port: what isn't HTTP goes through as it is, its flow counting the bytes.
    #[test]
    fn socks_tunnels_carry_bytes_both_ways_and_count_them() {
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        let target = echo();
        let port = target.port().to_be_bytes();
        let ok5 = vec![5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        let ok4 = vec![0, 0x5a, 0, 0, 0, 0, 0, 0];
        let cases = [
            (
                [&[5, 1, 0, 5, 1, 0, 3, 9][..], b"localhost", &port].concat(),
                ok5.clone(),
                "localhost",
            ),
            (
                [&[5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1][..], &port].concat(),
                ok5,
                "127.0.0.1",
            ),
            (
                [&[4, 1][..], &port, &[0, 0, 0, 1, 0], b"localhost\0"].concat(),
                ok4,
                "localhost",
            ),
        ];
        for (hello, ok, host) in cases {
            let (answer, echoed) = ping_socks(addr, &hello, ok.len());
            assert_eq!((answer, echoed.as_str()), (ok, "ping"), "{host}");
            let f = flow_when(&flows, |f| f.elapsed.is_some());
            assert!(f.tunnel());
            assert_eq!(f.url, format!("{host}:{}", target.port()));
            assert_eq!((f.request.size, f.response.size), (4, 4));
        }
    }

    /// Inside a SOCKS tunnel, plain HTTP is read as any request is, and while decrypting,
    /// so is HTTPS, its certificate for the name the app gave its TLS: an app that
    /// resolved it itself tunnels to an address.
    #[test]
    fn requests_through_socks_are_flows_https_too() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let ca = Arc::new(Ca::load(&cert, &key).unwrap());
        let net = Network {
            insecure: true,
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(ca)),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, net, controls);
        let app = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("socks5://{addr}")).unwrap())
            .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap())
            .build()
            .unwrap();
        let line = |req: &str| req.lines().next().unwrap_or_default().to_owned();
        let plain = crate::http::tests::serve(move |req| ("200 OK".into(), line(req)));
        let tls = tls_server();
        for url in [
            format!("http://{plain}/plain?x=1"),
            format!("https://localhost:{}/tls?x=1", tls.port()),
        ] {
            let body = rt.block_on(async { app.get(&url).send().await?.text().await });
            let path = &url[url.find("/p").or(url.find("/t")).unwrap()..];
            assert_eq!(body.unwrap(), format!("GET {path} HTTP/1.1"));
            let f = flow_when(&flows, |f| f.elapsed.is_some());
            assert_eq!(
                (f.method.as_str(), f.url.as_str(), f.status),
                ("GET", &*url, Some(200))
            );
        }
    }

    /// Past the cap the oldest flows go, the newest stay: a busy app left capturing
    /// overnight mustn't fill the memory.
    #[test]
    fn the_oldest_flows_go_past_the_cap() {
        let flows = Flows::new(|| {});
        let ids: Vec<u64> = (0..=MAX_FLOWS)
            .map(|i| flows.start("GET", &format!("http://a.test/{i}"), &HeaderMap::new()))
            .collect();
        let kept: Vec<u64> = flows.with(|l| l.iter().map(|f| f.id).collect());
        assert_eq!(kept, ids[1..]);
    }

    /// A kept body stops at its cap, its size still the whole: a large download mustn't
    /// fill the memory, nor read as smaller than it was.
    #[test]
    fn a_kept_body_stops_at_its_cap_but_counts_all() {
        let mut m = Message::default();
        m.take(&vec![b'a'; MAX_BODY - 1]);
        m.take(b"bc");
        assert_eq!((m.body.len(), m.size), (MAX_BODY, MAX_BODY as u64 + 1));
        assert!(m.cut() && m.body.ends_with(b"ab"));
    }

    /// A compressed answer reads as its text, as devtools show it (a GraphQL answer read as
    /// "274 B of binary data"): gzip, deflate wrapped or raw, br, and a cut one as far as it
    /// goes. What isn't compressed, or doesn't unpack, stays as it went.
    #[test]
    fn a_compressed_body_reads_as_its_text() {
        let text: String = (0..3000).map(|n| format!("{n},")).collect();
        let level = flate2::Compression::default();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), level);
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), level);
        let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), level);
        let mut br = brotli::CompressorWriter::new(Vec::new(), 4096, 5, 22);
        for w in [
            &mut gzip as &mut dyn std::io::Write,
            &mut zlib,
            &mut raw,
            &mut br,
        ] {
            w.write_all(text.as_bytes()).unwrap();
        }
        let packed = [
            ("gzip", gzip.finish().unwrap()),
            ("deflate", zlib.finish().unwrap()),
            ("deflate", raw.finish().unwrap()),
            ("br", br.into_inner()),
        ];
        let message = |coding: &str, body: &[u8]| Message {
            headers: vec![("Content-Encoding".into(), coding.into())],
            body: body.to_vec(),
            size: body.len() as u64,
            trailers: Vec::new(),
        };
        for (coding, body) in packed {
            assert!(body.len() < text.len() / 2, "{coding} packs");
            let m = message(coding, &body);
            assert_eq!(&*m.content(), text.as_bytes(), "{coding}");
            let cut = message(coding, &body[..body.len() / 2]);
            let start = cut.content();
            assert!(
                start.len() > 100 && text.as_bytes().starts_with(&start),
                "{coding} cut: {} B",
                start.len()
            );
        }
        let plain = Message {
            body: b"{}".to_vec(),
            ..Message::default()
        };
        assert!(matches!(plain.content(), Cow::Borrowed(b) if b == b"{}"));
        assert_eq!(&*message("gzip", b"not gzip").content(), b"not gzip");
    }

    /// The HAR imports back as the requests sent, their answers as examples; a tunnel,
    /// which had no request to replay, is left out.
    #[test]
    fn the_flows_save_as_a_har_that_imports_back() {
        let message = |headers: &[(&str, &str)], body: &[u8]| Message {
            headers: (headers.iter())
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.to_vec(),
            size: body.len() as u64,
            trailers: Vec::new(),
        };
        let flow = |method: &str, url: &str, request, status, response| Flow {
            id: 1,
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(86_400),
            method: method.into(),
            url: url.into(),
            request,
            status,
            response,
            elapsed: Some(Duration::from_millis(12)),
            error: None,
            applied: Vec::new(),
            messages: Vec::new(),
            dropped: 0,
            ended: None,
            mqtt: None,
        };
        let json = [("content-type", "application/json")];
        let post = flow(
            "POST",
            "http://api.test/items",
            message(&json, br#"{"a":1}"#),
            Some(201),
            message(&json, br#"{"id":9}"#),
        );
        let png = flow(
            "GET",
            "http://api.test/logo.png",
            message(&[], b""),
            Some(200),
            message(&[("content-type", "image/png")], &[0x89, b'P', 0xff]),
        );
        let tunnel = flow(
            "CONNECT",
            "api.test:443",
            message(&[], b""),
            Some(200),
            message(&[], b""),
        );
        let har = har(&[&post, &png, &tunnel]);
        assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 2);
        let entry = &har["log"]["entries"][0];
        assert_eq!(entry["startedDateTime"], "1970-01-02T00:00:00.000Z");
        assert_eq!(entry["time"], 12.0);
        assert_eq!(
            har["log"]["entries"][1]["response"]["content"]["encoding"],
            "base64"
        );

        let crate::postman::Import::Collection { requests, .. } = crate::har::import(&har) else {
            panic!("a collection")
        };
        let (_, req) = &requests[0];
        assert_eq!(
            (req.method.as_str(), req.url.as_str()),
            ("POST", "http://api.test/items")
        );
        assert_eq!(
            req.body,
            crate::model::Body::Json {
                text: r#"{"a":1}"#.into()
            }
        );
        assert_eq!(
            (req.examples[0].status, &*req.examples[0].body),
            (201, r#"{"id":9}"#)
        );

        let flows = Flows::new(|| {});
        *flows.list.lock().unwrap() = vec![post, png, tunnel];
        for (id, f) in (1..).zip(flows.list.lock().unwrap().iter_mut()) {
            f.id = id;
        }
        let mut saved = Vec::new();
        save_har(&flows, &mut saved).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), har);
    }

    /// What `mqtt::tests::exchange` sent and got, as the capture read it: each packet's side,
    /// type, header line and message, pings left out (they come when they come).
    fn mqtt_seen(f: &Flow) -> Vec<(bool, &'static str, String, String)> {
        (f.messages.iter())
            .filter_map(|m| {
                let p = m.mqtt.as_ref()?;
                let message = String::from_utf8_lossy(&m.data).into_owned();
                (!p.name().starts_with("PING"))
                    .then(|| (m.sent, p.name(), p.summary.clone(), message))
            })
            .collect()
    }

    /// What the VDI showed: apitool's own MQTT through the capture listed as a CONNECT with
    /// byte counts, nothing of what went. Now the flow is MQTT's, with every packet both
    /// ways: the login and will, the subscriptions, and each message's topic and payload,
    /// in 3.1.1 and in 5 (whose properties sit before the message).
    #[test]
    fn mqtt_through_the_proxy_reads_as_its_packets() {
        use crate::mqtt::tests::{broker, broker_v5, exchange, expected, request};
        let rt = runtime();
        let (addr, flows) = proxy(&rt, direct());
        for v5 in [false, true] {
            let net = Network {
                proxy: ProxyMode::Manual,
                proxy_url: format!("http://{addr}"),
                no_proxy: String::new(),
                ..Default::default()
            };
            let port = if v5 { broker_v5() } else { broker() };
            let url = format!("mqtt://127.0.0.1:{port}");
            assert_eq!(exchange(request(url, v5), net), expected(v5));
            let f = flow_when(&flows, |f| f.elapsed.is_some());
            assert_eq!(
                (f.mqtt, f.error.as_ref()),
                (Some(if v5 { 5 } else { 4 }), None)
            );
            let seen = mqtt_seen(&f);
            let (connect, rest) = seen.split_first().unwrap();
            assert_eq!((connect.0, connect.1), (true, "CONNECT"));
            assert!(connect.2.starts_with("tester · clean "), "{connect:?}");
            let fields = &f.messages[0].mqtt.as_ref().unwrap().fields;
            let login: Vec<_> = (fields.iter())
                .filter(|(k, _)| ["will", "username", "password"].contains(&k.as_str()))
                .cloned()
                .collect();
            assert_eq!(
                login,
                [
                    (
                        "will".into(),
                        "status/tester · QoS 1 · retain · offline".into()
                    ),
                    ("username".into(), "u".into()),
                    ("password".into(), "p".into()),
                ]
            );
            // Each side's in order; how the two interleave is the network's.
            let side = |sent: bool| -> Vec<_> {
                (rest.iter())
                    .filter(|m| m.0 == sent)
                    .map(|(_, name, line, message)| (*name, line.as_str(), message.as_str()))
                    .collect()
            };
            let (unsuback, bye) = match v5 {
                true => ("id 2 · Success", "Normal disconnection"),
                false => ("id 2", ""),
            };
            assert_eq!(
                side(true),
                [
                    ("SUBSCRIBE", "id 1 · a/# QoS 1, denied QoS 0", ""),
                    ("PUBLISH", "cmd · QoS 0", "ping"),
                    ("UNSUBSCRIBE", "id 2 · denied", ""),
                    ("SUBSCRIBE", "id 3 · b/# QoS 0", ""),
                    ("DISCONNECT", bye, ""),
                ],
                "v5 {v5}"
            );
            let (accepted, refused, granted) = match v5 {
                true => (
                    "Success",
                    "id 1 · Granted QoS 1, 0x87 Not authorized",
                    "id 3 · Granted QoS 0",
                ),
                false => (
                    "Connection Accepted",
                    "id 1 · QoS 1, 0x80 Failure",
                    "id 3 · QoS 0",
                ),
            };
            assert_eq!(
                side(false),
                [
                    ("CONNACK", accepted, ""),
                    ("SUBACK", refused, ""),
                    ("PUBLISH", "a/1 · QoS 0", "hello"),
                    ("PUBLISH", "a/echo · QoS 0", "echo cmd ping"),
                    ("UNSUBACK", unsuback, ""),
                    ("SUBACK", granted, ""),
                ],
                "v5 {v5}"
            );
            // MQTT 5's properties, the will's apart, as what the app set.
            let packet = |name: &str, sent: bool| {
                let m = (f.messages.iter()).find(|m| {
                    m.sent == sent && m.mqtt.as_ref().is_some_and(|p| p.summary.starts_with(name))
                });
                m.and_then(|m| m.mqtt.clone()).unwrap().fields
            };
            let has = |fields: &[(String, String)], k: &str, v: &str| {
                fields.iter().any(|(a, b)| a == k && b == v)
            };
            let cmd = packet("cmd", true);
            let connect = &f.messages[0].mqtt.as_ref().unwrap().fields;
            assert_eq!(
                [
                    has(&cmd, "Content Type", "text/plain"),
                    has(&cmd, "Response Topic", "reply/1"),
                    has(&cmd, "Message Expiry Interval", "60 s"),
                    has(&cmd, "User Property", "unit=°C"),
                    has(connect, "Will Message Expiry Interval", "300 s"),
                    has(connect, "Will Content Type", "text/plain"),
                ],
                [v5; 6],
                "{cmd:?} {connect:?}"
            );
        }
    }

    /// MQTT over WebSocket (ws:// to /mqtt, subprotocol "mqtt") while decrypting: the
    /// upgrade is a flow as any WebSocket's, and its binary messages read as the packets
    /// they carry rather than as hex.
    #[test]
    fn mqtt_over_websocket_reads_as_its_packets() {
        use crate::mqtt::tests::{exchange, expected, listen, request, serve_v5};
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let controls = Controls {
            decrypt: Mutex::new(Some(Arc::new(Ca::load(&cert, &key).unwrap()))),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, direct(), controls);
        let net = Network {
            proxy: ProxyMode::Manual,
            proxy_url: format!("http://{addr}"),
            no_proxy: String::new(),
            ..Default::default()
        };
        let url = format!("ws://127.0.0.1:{}/mqtt", listen(true, serve_v5));
        assert_eq!(exchange(request(url.clone(), true), net), expected(true));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!((f.status, f.mqtt), (Some(101), Some(5)));
        let published: Vec<_> = (mqtt_seen(&f).into_iter())
            .filter(|m| m.1 == "PUBLISH")
            .map(|m| (m.0, m.2, m.3))
            .collect();
        assert_eq!(
            published,
            [
                (false, "a/1 · QoS 0".into(), "hello".into()),
                (true, "cmd · QoS 0".into(), "ping".into()),
                (false, "a/echo · QoS 0".into(), "echo cmd ping".into()),
            ]
        );
        assert!(
            (f.messages.iter()).all(|m| m.mqtt.is_some() || m.opcode >= 8),
            "every binary message read: {:?}",
            f.messages
        );
    }

    /// mqtts while decrypting: its TLS isn't HTTP's, so it went to the HTTP reader and the
    /// connection broke. Now what isn't HTTP goes on over TLS of the proxy's own (with the
    /// network settings' client certificate, which this broker insists on), and is read as
    /// MQTT as plain MQTT is.
    #[test]
    fn mqtts_while_decrypting_goes_through_and_reads_as_its_packets() {
        use crate::mqtt::tests::{exchange, expected, listen_tls, request, serve_v3, tls_broker};
        let rt = runtime();
        let client = rcgen::generate_simple_self_signed(vec!["client.test".into()]).unwrap();
        let dir = std::env::temp_dir();
        let id = std::process::id();
        let client_pem = dir.join(format!("apitool-capture-mqtts-client-{id}.pem"));
        let pem = client.signing_key.serialize_pem() + &client.cert.pem();
        std::fs::write(&client_pem, pem).unwrap();
        let (cert, key) = Ca::generate().unwrap();
        let ca_pem = dir.join(format!("apitool-capture-mqtts-ca-{id}.pem"));
        std::fs::write(&ca_pem, &cert).unwrap();
        // The broker's own certificate is self-signed: only apitool's side checks it.
        let net = Network {
            insecure: true,
            client_cert: client_pem.display().to_string(),
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(Arc::new(Ca::load(&cert, &key).unwrap()))),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, net, controls);
        let app = Network {
            proxy: ProxyMode::Manual,
            proxy_url: format!("http://{addr}"),
            no_proxy: String::new(),
            ca_file: ca_pem.display().to_string(),
            ..Default::default()
        };
        let port = listen_tls(tls_broker(client.cert.der()), serve_v3);
        let url = format!("mqtts://localhost:{port}");
        let events = exchange(request(url, false), app);
        std::fs::remove_file(&client_pem).unwrap();
        std::fs::remove_file(&ca_pem).unwrap();
        assert_eq!(events, expected(false));
        let f = flow_when(&flows, |f| f.elapsed.is_some());
        assert_eq!(
            (f.url.as_str(), f.mqtt, f.error.as_ref()),
            (&*format!("localhost:{port}"), Some(4), None)
        );
        let published: Vec<_> = (mqtt_seen(&f).into_iter())
            .filter(|m| m.1 == "PUBLISH")
            .map(|m| (m.0, m.3))
            .collect();
        assert_eq!(
            published,
            [
                (false, "hello".into()),
                (true, "ping".into()),
                (false, "echo cmd ping".into()),
            ]
        );
    }

    /// A browser opens its TLS ahead and speaks only later: ALPN, not the first word, says
    /// it's HTTP, so a request well past `FIRST_WORD` is still read as one, not passed on
    /// as bytes to the server.
    #[test]
    fn https_whose_app_speaks_late_is_still_read_as_http() {
        let rt = runtime();
        let (cert, key) = Ca::generate().unwrap();
        let net = Network {
            insecure: true,
            ..direct()
        };
        let controls = Controls {
            decrypt: Mutex::new(Some(Arc::new(Ca::load(&cert, &key).unwrap()))),
            ..Default::default()
        };
        let (addr, flows) = proxy_with(&rt, net, controls);
        let (server, _) = h2_server(&rt, true);
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let target = format!("localhost:{}", server.port());
        write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
        let head = crate::http::tests::read_request(&mut s);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(cert.as_bytes()).unwrap())
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = (rustls::ClientConfig::builder_with_provider(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, s);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock).unwrap();
        }
        std::thread::sleep(FIRST_WORD + Duration::from_millis(300));
        write!(tls, "GET /late HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        let mut chunk = [0u8; 4096];
        // Chunked: "pong" in it, not at its end.
        while !answer.windows(4).any(|w| w == b"pong") {
            let n = tls.read(&mut chunk).unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&answer));
            answer.extend_from_slice(&chunk[..n]);
        }
        let f = flow_when(&flows, |f| f.status.is_some());
        assert_eq!(
            (f.method.as_str(), f.url.as_str(), f.status),
            ("GET", &*format!("https://{target}/late"), Some(200))
        );
    }

    /// MQTT over WebSocket: a message cut at `MAX_BODY` shows as the message it is, and
    /// reading starts again at the next one, on whichever side, instead of taking what
    /// follows for the rest of the cut packet.
    #[test]
    fn mqtt_over_websocket_cut_at_the_cap_starts_again_at_the_next_message() {
        let level = OnceLock::new();
        level.set(4).unwrap();
        let small = b"\x30\x05\x00\x01thi";
        // A PUBLISH past the cap, then two small ones.
        let mut big = vec![0x30, 0x83, 0x80, 0x10, 0x00, 0x01, b't'];
        big.resize(7 + 0x40000, b'x');
        for sent in [false, true] {
            let mut side = Reading::new(sent, Carries::MqttWebSocket, &level);
            let mask = sent.then_some([1, 2, 3, 4]);
            let mut bytes = ws_frame(true, false, 2, &big, mask);
            for _ in 0..2 {
                bytes.extend(ws_frame(true, false, 2, small, mask));
            }
            let got = side.feed(&bytes);
            let seen: Vec<_> = (got.iter())
                .map(|m| (m.sent, m.mqtt.as_ref().map(|p| p.summary.clone()), m.size))
                .collect();
            let publish = Some("t · QoS 0".to_owned());
            assert_eq!(
                seen,
                [
                    (sent, None, big.len() as u64),
                    (sent, publish.clone(), 2),
                    (sent, publish, 2),
                ]
            );
        }
    }
}
