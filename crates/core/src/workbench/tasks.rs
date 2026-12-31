//! What the window runs in the background: sends, streams, servers, the capture and load tests, and what they report.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crate::graphql;
use crate::i18n::t;
use crate::loadtest::Stats;
use crate::model::{self, Request};
use crate::runner::{Outcome, RunItem};
use crate::script::Changes;
use crate::stream;
use crate::workbench::editor::Compose;
use crate::workbench::log::{Log, LogFilter};
use crate::workbench::mcp::WindowCall;
use crate::workbench::text::BytesView;

pub enum Msg {
    Response(PathBuf, Box<Outcome>),
    Status(String),
    RunItem(u64, RunItem),
    RunDone(u64, Changes, Changes),
    /// GraphQL introspection result for the URL it was fetched from.
    Schema(String, Result<graphql::Schema, String>),
    /// gRPC reflection finished: how many services the server has.
    Reflected(Result<usize, String>),
    Latest(Result<crate::update::Release, String>),
    /// An update was installed, or why not.
    Installed(crate::update::Release, Result<(), String>),
    Synced(Result<crate::sync::Outcome, String>),
    /// A send waits to hear whether its files may go.
    Upload(crate::uploads::Ask),
}

pub struct Pending {
    pub path: PathBuf,
    /// As edited when sent, for history.
    pub request: Request,
    pub started: Instant,
    pub abort: tokio::task::AbortHandle,
}

/// The window's MCP endpoint (Settings > MCP) while it serves.
pub struct McpHost {
    pub addr: std::net::SocketAddr,
    /// The host and port Settings asked for, to tell when they change.
    pub bind: (String, u16),
    pub token: String,
    pub calls: mpsc::Receiver<WindowCall>,
    pub stop: Arc<AtomicBool>,
}

/// A live (or just ended) WebSocket/SSE connection or gRPC stream for the open request.
pub struct StreamSession {
    pub path: PathBuf,
    pub started: Instant,
    /// `started` on the wall clock: the log shows times of day, to match a server's logs.
    pub opened: std::time::SystemTime,
    /// Written by the connection's task, not passed through `Msg`: a queue would grow
    /// without bound while the window is minimized and nothing drains it.
    pub log: Arc<std::sync::Mutex<Log>>,
    /// The event shown whole below the list, counted from the first one ever logged, and
    /// its text as shown.
    pub selected: Option<(u64, String)>,
    /// WebSocket, MQTT and client-streaming gRPC; dropping it makes the task send a Close
    /// frame (WebSocket), DISCONNECT (MQTT) or half-close (gRPC).
    pub outgoing: Option<Outgoing>,
    /// gRPC: (proto, method), to check messages before they are sent.
    pub grpc: Option<(String, String)>,
    /// Socket.IO, whose messages are checked before they are sent too.
    pub socketio: bool,
    pub live: bool,
    pub filter: LogFilter,
    pub abort: tokio::task::AbortHandle,
}

pub enum Outgoing {
    Text(tokio::sync::mpsc::UnboundedSender<stream::Frame>),
    Mqtt(tokio::sync::mpsc::UnboundedSender<crate::mqtt::Command>),
    Nats(tokio::sync::mpsc::UnboundedSender<crate::nats::Command>),
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Stops serving when dropped.
pub struct MockServer {
    pub url: String,
    pub folder: String,
    pub abort: tokio::task::AbortHandle,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// The capture pane: its flows stay after Stop, to look through, until it's closed.
pub struct CaptureView {
    pub flows: crate::capture::Flows,
    /// While it listens.
    pub server: Option<Listening>,
    pub filter: String,
    /// The flow shown under the list.
    pub picked: Option<u64>,
    /// How its bodies and messages show.
    pub shown_as: BytesView,
    /// Decrypt HTTPS and the rules, shared with the proxy, which reads them per exchange.
    pub controls: Arc<crate::capture::Controls>,
    /// The system's proxy points here (what it was is in the workspace).
    pub system: bool,
    /// Listening on every interface, not 127.0.0.1 only: WSL, a VM or a phone can use it.
    pub open: bool,
    /// The port to listen on; another when it's taken.
    pub port: u16,
    /// The OS's connection table shows instead of the flows.
    pub conns_shown: bool,
    pub conns: crate::conns::Table,
    /// The trust guide's tab, of `trust_ui`'s.
    pub trust: usize,
    /// Where the CA was last exported to, for the guide's commands to name.
    pub ca_file: Option<String>,
    /// Make a new CA was clicked once; the next click replaces it.
    /// A new CA was made while this view was open: the guide says to take the old one back.
    pub renewed: bool,
}

/// Where the capture listens, the same in its pane and the status bar: on every interface
/// once other devices are let in, though this machine's apps still use 127.0.0.1.
pub fn listening_on(view: Option<&CaptureView>, addr: std::net::SocketAddr) -> String {
    match view.is_some_and(|v| v.open) {
        true => format!("0.0.0.0:{}", addr.port()),
        false => addr.to_string(),
    }
}

/// Stops the capture proxy when dropped.
pub struct Listening {
    /// Where apps on this machine reach it: 127.0.0.1, whichever it listens on.
    pub addr: std::net::SocketAddr,
    /// This machine's address on its network, while other devices are let in.
    pub lan: Option<std::net::IpAddr>,
    pub abort: tokio::task::AbortHandle,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Load-test pane for the open request; replaces the response pane while shown.
pub struct LoadView {
    pub vus: usize,
    pub secs: u64,
    pub stats: Option<Arc<std::sync::Mutex<Stats>>>,
    pub abort: Option<tokio::task::AbortHandle>,
}

impl Drop for LoadView {
    fn drop(&mut self) {
        if let Some(a) = &self.abort {
            a.abort();
        }
    }
}

impl StreamSession {
    /// Err when a gRPC message doesn't fit the method: refused here, so a typo doesn't
    /// end the call. MQTT publishes to the open request's topic, as it is now.
    pub fn send_compose(
        &self,
        c: &Compose,
        draft: Option<&Request>,
        vars: &HashMap<String, String>,
    ) -> Result<(), String> {
        let event = c.event.trim();
        match &self.outgoing {
            None => {}
            Some(Outgoing::Text(_))
                if c.text.is_empty() && !(self.socketio && !event.is_empty()) => {}
            Some(Outgoing::Text(tx)) => {
                if let Some((proto, rpc)) = &self.grpc {
                    crate::grpc::check(proto, rpc, &c.text)?;
                }
                let frame = match (self.socketio, self.grpc.is_some(), c.encoding) {
                    (true, ..) => {
                        // Checked here, beside the box, rather than lost in the log.
                        let args = match event {
                            "" => stream::event_args(&c.text)?,
                            name => stream::event_with(name, &c.text),
                        };
                        match c.ack {
                            true => stream::Frame::Ack(args),
                            false => stream::Frame::Text(args),
                        }
                    }
                    // Bytes are WebSocket's only: the encoding is kept across kinds.
                    (false, false, 1) => stream::Frame::Binary(model::decode_base64(&c.text)?),
                    (false, false, 2) => stream::Frame::Binary(model::decode_hex(&c.text)?),
                    _ => stream::Frame::Text(c.text.clone()),
                };
                let _ = tx.send(frame);
            }
            // An empty message is fine: retained, it clears what the broker keeps.
            Some(Outgoing::Mqtt(tx)) => {
                let draft = draft.ok_or(t("no request is open"))?;
                let m = &draft.mqtt;
                let topic = model::resolve(m.topic.trim(), vars, &mut Vec::new());
                if topic.is_empty() {
                    return Err(t("Publish needs a topic").into());
                }
                if topic.contains(['+', '#']) {
                    return Err(t("+ and # are for subscribing; publish to one topic").into());
                }
                let r = |s: &str| model::resolve(s, vars, &mut Vec::new());
                let properties: Vec<_> = (m.user_properties.iter())
                    .filter(|p| p.enabled && !p.key.trim().is_empty())
                    .map(|p| (r(p.key.trim()), r(&p.value)))
                    .collect();
                let publish = crate::mqtt::Publish {
                    topic,
                    qos: m.qos,
                    retain: m.retain,
                    payload: c.text.clone(),
                    properties,
                    content_type: r(m.content_type.trim()),
                    response_topic: r(m.response_topic.trim()),
                    expiry_secs: m.expiry_secs,
                };
                let extras = !publish.content_type.is_empty()
                    || !publish.response_topic.is_empty()
                    || publish.expiry_secs > 0;
                // ponytail: goes by the request's version now, not the connection's; they
                // differ only if it's switched while connected.
                if !draft.effective_settings().mqtt_v5 && (!publish.properties.is_empty() || extras)
                {
                    return Err(t("Message properties need MQTT 5.0 (Settings)").into());
                }
                let _ = tx.send(crate::mqtt::Command::Publish(publish));
            }
            Some(Outgoing::Nats(tx)) => {
                let d = draft.ok_or(t("no request is open"))?;
                let r = |s: &str| model::resolve(s, vars, &mut Vec::new());
                let subject = r(d.nats.subject.trim());
                if subject.is_empty() {
                    return Err(t("Publish needs a subject").into());
                }
                if subject.contains(['*', '>', ' ']) {
                    return Err(t("* and > are for subscribing; publish to one subject").into());
                }
                // The request's own rows only: a folder's are HTTP's.
                let headers = (d.headers.iter())
                    .filter(|h| h.enabled && !h.key.trim().is_empty())
                    .map(|h| (r(h.key.trim()), r(&h.value)))
                    .collect();
                let publish = crate::nats::Publish {
                    subject,
                    reply: r(d.nats.reply.trim()),
                    headers,
                    payload: c.text.clone(),
                    send: d.nats.send,
                };
                let _ = tx.send(crate::nats::Command::Publish(publish));
            }
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn events(&self) -> Vec<(std::time::Duration, stream::Event)> {
        self.log.lock().unwrap().events.iter().cloned().collect()
    }

    /// NATS's Subjects and Key-value tabs: something for the live connection to do.
    pub fn nats(&self, command: crate::nats::Command) {
        if let Some(Outgoing::Nats(tx)) = &self.outgoing {
            let _ = tx.send(command);
        }
    }

    /// MQTT and NATS: has the live connection follow the request's topics or subjects.
    pub fn resubscribe(&self, req: &Request, vars: &HashMap<String, String>) {
        match &self.outgoing {
            Some(Outgoing::Mqtt(tx)) => {
                let (req, _) = req.resolved(vars);
                let want = req.mqtt.topics.into_iter().map(|t| (t.filter, t.qos));
                let _ = tx.send(crate::mqtt::Command::Topics(want.collect()));
            }
            Some(Outgoing::Nats(tx)) => {
                let (req, _) = req.resolved(vars);
                let want = req.nats.subjects.into_iter().map(|s| crate::nats::Sub {
                    subject: s.subject,
                    queue: s.queue,
                    stream: s.stream,
                    from: s.from,
                });
                let _ = tx.send(crate::nats::Command::Subjects(want.collect()));
            }
            _ => {}
        }
    }
}
