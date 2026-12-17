//! Which tab each pane shows, and what the window waits on: an update, a repeating send.

use std::path::PathBuf;
use std::time::{Duration, Instant};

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
