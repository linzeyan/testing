//! The quick switcher and the tree's filter: what a query finds and in which order.

use crate::i18n::{n_, t};
use crate::store::Node;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub enum Go {
    Request(PathBuf),
    /// Opens its settings.
    Folder(PathBuf),
    Env(String),
    Action(Action),
}

/// What a button somewhere already does, for whoever's hands are on the keyboard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    NewRequest,
    NewFolder,
    NewEnv,
    Globals,
    RunCollection,
    Capture,
    ImportAny,
    Network,
    Cookies,
    Sidebar,
    SideBySide,
    Response,
    Settings,
    Shortcuts,
}

pub const ACTIONS: [(&str, Action); 14] = [
    (n_("New request"), Action::NewRequest),
    (n_("New collection"), Action::NewFolder),
    (n_("New environment"), Action::NewEnv),
    (n_("Edit globals"), Action::Globals),
    (n_("Run all collections"), Action::RunCollection),
    (n_("Capture traffic (HTTP or SOCKS proxy)"), Action::Capture),
    (n_("Import (Postman, OpenAPI, Swagger)"), Action::ImportAny),
    (
        n_("Network settings (proxy, certificates)"),
        Action::Network,
    ),
    (n_("Cookies"), Action::Cookies),
    (n_("Show or hide the sidebar"), Action::Sidebar),
    (n_("Side by side or stacked"), Action::SideBySide),
    (n_("Show or hide the response"), Action::Response),
    (n_("Settings (theme, fonts, text size)"), Action::Settings),
    (n_("Keyboard shortcuts"), Action::Shortcuts),
];

/// What Ctrl+K can jump to or do: (label, badge, target, a request's URL). Requests and
/// folders are labelled by their place in the tree, so two "get user"s in different folders
/// can be told apart.
pub fn switch_targets(
    nodes: &[Node],
    root: &Path,
    envs: &[String],
) -> Vec<(String, String, Go, String)> {
    // "folder/sub/name": folders by their path, a request by its name in its folder's.
    pub fn walk(nodes: &[Node], at: &str, out: &mut Vec<(String, String, Go, String)>) {
        let label = |name: &str| match at {
            "" => name.to_owned(),
            at => format!("{at}/{name}"),
        };
        for node in nodes {
            match node {
                Node::Folder {
                    name,
                    path,
                    children,
                    ..
                } => {
                    let go = Go::Folder(path.clone());
                    out.push((label(name), "DIR".to_owned(), go, String::new()));
                    walk(children, &label(name), out);
                }
                Node::Request {
                    name,
                    path,
                    method,
                    url,
                    ..
                } => {
                    let go = Go::Request(path.clone());
                    out.push((label(name), method.clone(), go, url.clone()));
                }
            }
        }
    }
    let _ = root;
    let mut out = Vec::new();
    walk(nodes, "", &mut out);
    let envs = envs.iter().map(|e| {
        (
            e.clone(),
            "ENV".to_owned(),
            Go::Env(e.clone()),
            String::new(),
        )
    });
    out.extend(envs);
    out.extend((ACTIONS.iter()).map(|(label, a)| {
        (
            t(label).to_owned(),
            "CMD".to_owned(),
            Go::Action(*a),
            String::new(),
        )
    }));
    out
}

/// What `switch_targets` lists: (label, badge, target, a request's URL).
pub type Target = (String, String, Go, String);

/// Ctrl+K's rows for `query`, best first, each with whether it was found by its URL.
/// Nothing typed: the open `tabs` in their order, then environments and actions, as VS
/// Code's and Postman's lists start (the 12 shortest labels were arbitrary).
pub fn hits<'a>(targets: &'a [Target], tabs: &[&PathBuf], query: &str) -> Vec<(&'a Target, bool)> {
    let typed = query.trim().to_lowercase();
    let mut hits: Vec<_> = (targets.iter())
        .filter_map(|t| {
            if typed.is_empty() {
                let at: (usize, usize) = match &t.2 {
                    Go::Request(p) => (0, tabs.iter().position(|q| *q == p)?),
                    Go::Env(_) => (1, 0),
                    Go::Action(_) => (2, 0),
                    Go::Folder(_) => return None,
                };
                return Some(((false, at.0, at.1), t, false));
            }
            // A URL only holding what's typed: scattered letters are in most of them.
            let url = (t.3.to_lowercase().find(&typed)).map(|at| (false, at, t.3.len()));
            let rank = fuzzy(&t.0, query).into_iter().chain(url).min()?;
            Some((rank, t, url.is_some()))
        })
        .collect();
    hits.sort_by_key(|(rank, ..)| *rank);
    hits.truncate(12);
    hits.into_iter().map(|(_, t, by_url)| (t, by_url)).collect()
}

/// Case-insensitive: `query`'s letters in `label` in order, or None. Lower ranks first: a
/// plain substring before scattered letters, then the earlier match, then the shorter label.
pub fn fuzzy(label: &str, query: &str) -> Option<(bool, usize, usize)> {
    let (label, query) = (label.to_lowercase(), query.trim().to_lowercase());
    if let Some(at) = label.find(&query) {
        return Some((false, at, label.len()));
    }
    let mut rest = label.chars();
    let scattered = query.chars().filter(|c| !c.is_whitespace());
    scattered
        .clone()
        .all(|c| rest.any(|l| l == c))
        .then_some((true, 0, label.len()))
}

/// The tree with only the requests whose name contains `query` (lowercase), and the
/// folders leading to them. A folder whose own name matches keeps all it holds.
pub fn filtered(nodes: &[Node], query: &str) -> Vec<Node> {
    let hit = |name: &str| name.to_lowercase().contains(query);
    nodes
        .iter()
        .filter_map(|node| match node {
            Node::Folder { name, .. } if hit(name) => Some(node.clone()),
            Node::Folder {
                name,
                path,
                children,
                sort,
            } => {
                let children = filtered(children, query);
                (!children.is_empty()).then(|| Node::Folder {
                    name: name.clone(),
                    path: path.clone(),
                    children,
                    sort: *sort,
                })
            }
            Node::Request { name, .. } => hit(name).then(|| node.clone()),
        })
        .collect()
}

/// Without what's inside another of them: a folder moved or deleted takes it along.
pub fn outermost(paths: &[PathBuf]) -> Vec<PathBuf> {
    let all: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let inside = |p: &PathBuf| p.ancestors().skip(1).any(|dir| all.contains(dir));
    paths.iter().filter(|p| !inside(p)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_ranks_whole_words_before_scattered_letters() {
        assert_eq!(fuzzy("users/get user", "adm"), None);
        let mut labels = ["admin/get user", "users/get", "orders/target"];
        labels.sort_by_key(|l| fuzzy(l, "get").unwrap());
        // Earlier first ("target" holds "get" late); the same place goes to the shorter.
        assert_eq!(labels, ["users/get", "admin/get user", "orders/target"]);
        assert!(fuzzy("admin/get user", "adm get").is_some_and(|r| r.0));
        assert!(fuzzy("orders/target", "ordtar").is_some_and(|r| r.0));
        assert!(fuzzy("orders/get", "get") < fuzzy("orders/gxext", "get"));
    }
}
