//! The window's MCP endpoint: where clients reach it and the setup each client is given.

use std::path::Path;
use std::sync::mpsc;

use crate::i18n::t;

/// A tool call for the window from the MCP thread, answered on the next frame.
pub struct WindowCall {
    pub name: String,
    pub args: serde_json::Value,
    pub reply: mpsc::Sender<Result<serde_json::Value, String>>,
}

/// Where a client reaches a listener: one on every interface (0.0.0.0, ::) answers on
/// loopback.
pub fn reach(mut addr: std::net::SocketAddr) -> std::net::SocketAddr {
    use std::net::{Ipv4Addr, Ipv6Addr};
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.is_ipv4() {
            true => Ipv4Addr::LOCALHOST.into(),
            false => Ipv6Addr::LOCALHOST.into(),
        });
    }
    addr
}

/// The MCP clients Settings has a setup for.
pub const MCP_CLIENTS: [&str; 3] = ["Claude Code", "Claude Desktop", "Cursor"];

/// Where apitool-cli should be: beside the running app.
pub fn cli_path() -> std::io::Result<std::path::PathBuf> {
    let name = match cfg!(windows) {
        true => "apitool-cli.exe",
        false => "apitool-cli",
    };
    std::env::current_exe().map(|exe| exe.with_file_name(name))
}

/// What Settings says under the client's setup: where it goes.
pub fn mcp_hint(client: usize) -> &'static str {
    match client {
        0 => t("Run it in a terminal; add --scope user for every project."),
        1 => t(
            "Add it to claude_desktop_config.json (Claude's Settings > Developer > Edit Config), then restart Claude.",
        ),
        _ => t("Add it to ~/.cursor/mcp.json, or .cursor/mcp.json in a project."),
    }
}

/// What `MCP_CLIENTS[client]` is told to start: apitool-cli serving the workspace at
/// `root`, or with `window`, relaying to this window.
pub fn mcp_setup(client: usize, cli: &Path, root: &Path, window: bool) -> String {
    let mut args = vec![
        "mcp".to_owned(),
        "--workspace".into(),
        root.display().to_string(),
    ];
    if window {
        args.push("--window".into());
    }
    if client > 0 {
        let setup =
            serde_json::json!({ "mcpServers": { "apitool": { "command": cli, "args": args } } });
        return serde_json::to_string_pretty(&setup).unwrap_or_default();
    }
    // Double quotes read the same in sh, PowerShell and cmd.
    let quote = |word: String| match word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./:\\".contains(c))
    {
        true => word,
        false => format!("\"{}\"", word.replace('"', "\\\"")),
    };
    let words: Vec<String> = std::iter::once(cli.display().to_string())
        .chain(args)
        .map(quote)
        .collect();
    format!("claude mcp add apitool -- {}", words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each client gets the setup it reads, with paths it can take as they are.
    #[test]
    fn mcp_setups_fit_each_client() {
        let (cli, root) = (Path::new("/Apps/api tool/apitool-cli"), Path::new("/w/s"));
        assert_eq!(
            mcp_setup(0, cli, root, false),
            r#"claude mcp add apitool -- "/Apps/api tool/apitool-cli" mcp --workspace /w/s"#
        );
        let desktop: serde_json::Value =
            serde_json::from_str(&mcp_setup(1, cli, root, true)).unwrap();
        let server = &desktop["mcpServers"]["apitool"];
        assert_eq!(server["command"], "/Apps/api tool/apitool-cli");
        assert_eq!(
            server["args"],
            serde_json::json!(["mcp", "--workspace", "/w/s", "--window"])
        );
    }
}
