//! The egui edition's window. What it shares with the GPUI edition is in `apitool_core`.

use apitool_core::{
    auth, binary, capture, codegen, conns, cookies, curl, docs, graphql, grpc, har, hawk, http,
    i18n, import, insomnia, jsonpath, jwt, loadtest, logfile, mcp, mock, model, mqtt, nats, net,
    oauth1, postman, runner, script, store, stream, sync, sysproxy, update, vault, workbench,
    xpath,
};

pub mod app;
pub mod appearance;
mod codeedit;
mod icons;
#[cfg(target_os = "macos")]
mod menu;
pub mod paint;
mod syntax;
mod varedit;
