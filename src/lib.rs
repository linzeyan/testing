//! The egui edition's window. What it shares with the GPUI edition is in `apitool_core`.

#[cfg(test)]
use apitool_core::script;
use apitool_core::{
    auth, capture, codegen, conns, graphql, grpc, hawk, http, i18n, jwt, logfile, model, nats, net,
    oauth1, runner, store, stream, sync, update, uploads, workbench,
};

pub mod app;
pub mod appearance;
mod codeedit;
mod icons;
#[cfg(target_os = "macos")]
mod menu;
pub mod paint;
mod syntax;
mod titlebar;
mod varedit;
