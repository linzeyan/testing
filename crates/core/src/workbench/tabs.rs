//! Which tab each pane shows, and what the window waits on: an update, a repeating send.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::i18n::t;
use crate::model::{Auth, KeyValue, Request};

/// Where looking for and installing an update is at.
pub enum Update {
    Idle,
    Checking,
    UpToDate,
    Available(crate::update::Release),
    Installing(String),
    /// Used from the next start.
    Installed(String),
    Failed(String),
}

#[derive(PartialEq, Clone, Copy)]
pub enum ReqTab {
    Params,
    Headers,
    Body,
    Auth,
    Scripts,
    /// Variables set from the response.
    Vars,
    Asserts,
    Settings,
    Examples,
    Docs,
    /// MQTT only.
    Topics,
    /// MQTT only: user properties.
    Properties,
    /// NATS only: what it subscribes to.
    Subjects,
    /// NATS only: a key-value bucket's keys.
    Kv,
}

impl ReqTab {
    /// The sub-tabs a kind of request has, in order; the first is where it lands when the
    /// tab shown doesn't apply to it. Examples follow when there are any.
    pub fn of(method: &str) -> &'static [ReqTab] {
        use ReqTab::*;
        match method {
            // The query is the request, as Postman and Hoppscotch put it first.
            "GRAPHQL" => &[
                Body, Params, Headers, Auth, Scripts, Vars, Asserts, Settings, Docs,
            ],
            // The handshake is a GET with no body, and nothing runs scripts on a stream.
            "WS" | "SSE" => &[Params, Headers, Auth, Settings, Docs],
            "SOCKETIO" => &[Params, Headers, Body, Auth, Settings, Docs],
            "MQTT" => &[Topics, Properties, Auth, Settings, Docs],
            // Headers are the message's, sent with each publish.
            "NATS" => &[Subjects, Kv, Headers, Auth, Settings, Docs],
            // The URL is the server: params would end up in the method's path.
            "GRPC" => &[Body, Headers, Auth, Scripts, Vars, Asserts, Settings, Docs],
            _ => &[
                Params, Headers, Body, Auth, Scripts, Vars, Asserts, Settings, Docs,
            ],
        }
    }

    /// What the tab says for `d`, with a count of the rows it sends, and whether it holds
    /// something set (marked by a dot).
    pub fn label(self, d: &Request) -> (String, bool) {
        let count = |kv: &[KeyValue]| kv.iter().filter(|p| p.enabled && !p.key.is_empty()).count();
        let tab = |n: usize, name: &str| match n {
            0 => name.to_owned(),
            n => format!("{name} ({n})"),
        };
        let method = d.method.as_str();
        match self {
            ReqTab::Params => (
                tab(count(&d.params) + count(&d.path_vars), t("Params")),
                false,
            ),
            // gRPC's name for them, as in Postman: they go out as metadata.
            ReqTab::Headers => {
                let name = match method {
                    "GRPC" => t("Metadata"),
                    _ => t("Headers"),
                };
                (tab(count(&d.headers), name), false)
            }
            ReqTab::Body => {
                let name = match method {
                    "GRAPHQL" => t("Query"),
                    "GRPC" => t("Message"),
                    "SOCKETIO" => t("Auth payload"),
                    _ => t("Body"),
                };
                (name.to_owned(), method != "GRAPHQL" && !d.body.is_empty())
            }
            ReqTab::Auth => {
                let set = !matches!(d.effective_auth(), Auth::None | Auth::Inherit);
                (t("Auth").to_owned(), set)
            }
            ReqTab::Scripts => {
                let set = !d.pre_request.trim().is_empty() || !d.tests.trim().is_empty();
                (t("Scripts").to_owned(), set)
            }
            ReqTab::Vars => (tab(count(&d.response_vars), t("Vars")), false),
            ReqTab::Asserts => (tab(count(&d.asserts), t("Asserts")), false),
            // How the request connects, whatever its kind; MQTT and Socket.IO add their own
            // protocol's settings.
            ReqTab::Settings => {
                let default = d.settings.is_default()
                    && match method {
                        "MQTT" => d.mqtt.with_default_connection() == d.mqtt,
                        "NATS" => d.nats.with_default_connection() == d.nats,
                        "SOCKETIO" => d.socketio.is_default(),
                        _ => true,
                    };
                (t("Settings").to_owned(), !default)
            }
            ReqTab::Docs => (t("Docs").to_owned(), !d.description.trim().is_empty()),
            ReqTab::Topics => {
                let topics = d.mqtt.topics.iter();
                let on = topics.filter(|t| t.enabled && !t.filter.is_empty()).count();
                (tab(on, t("Topics")), false)
            }
            ReqTab::Properties => {
                let m = &d.mqtt;
                let extras = [
                    !m.content_type.trim().is_empty(),
                    !m.response_topic.trim().is_empty(),
                    m.expiry_secs > 0,
                ];
                let n = count(&m.user_properties) + extras.into_iter().filter(|&set| set).count();
                (tab(n, t("Properties")), false)
            }
            ReqTab::Subjects => {
                let subjects = d.nats.subjects.iter();
                let on = subjects
                    .filter(|s| s.enabled && !s.subject.is_empty())
                    .count();
                (tab(on, t("Subjects")), false)
            }
            ReqTab::Kv => (t("Key-value").to_owned(), !d.nats.bucket.is_empty()),
            ReqTab::Examples => (tab(d.examples.len(), t("Examples")), false),
        }
    }

    /// The tabs `d` shows: its kind's, then Examples when it has any.
    pub fn shown(d: &Request) -> Vec<ReqTab> {
        let mut all = ReqTab::of(&d.method).to_vec();
        if !d.examples.is_empty() {
            all.push(ReqTab::Examples);
        }
        all
    }

    /// `current`, or the first tab `d` has when it has no such tab.
    pub fn fit(current: ReqTab, d: &Request) -> ReqTab {
        let shown = ReqTab::shown(d);
        match shown.contains(&current) {
            true => current,
            false => shown[0],
        }
    }
}

/// App settings' tabs.
#[derive(PartialEq, Clone, Copy)]
pub enum SettingsTab {
    General,
    Network,
    Updates,
    Mcp,
    Sync,
}

#[derive(PartialEq, Clone, Copy)]
pub enum FolderTab {
    Vars,
    Params,
    Headers,
    Auth,
    Scripts,
    Settings,
    Docs,
}

#[derive(PartialEq, Clone, Copy)]
pub enum ScriptTab {
    Pre,
    Post,
}

#[derive(PartialEq, Clone, Copy)]
pub enum RespTab {
    Body,
    Headers,
    Cookies,
    Timeline,
    Tests,
    Console,
}

pub struct Repeat {
    pub path: PathBuf,
    pub every: Duration,
    pub next: Instant,
}
