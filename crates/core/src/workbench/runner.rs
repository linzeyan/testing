//! The collection runner's pane: scope, order, options and the run in progress.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::runner::{RunItem, RunOptions};
use crate::store::Node;

/// Collection runner pane. Settings persist while the pane is open; results are summaries only.
pub struct RunnerView {
    pub scope: PathBuf,
    pub title: String,
    pub iterations: usize,
    pub data_path: String,
    pub delay_ms: u64,
    /// The scope's requests in run order, each ticked to run or not.
    pub order: Vec<(PathBuf, bool)>,
    /// The scope's requests in tree order.
    pub tree: Vec<PathBuf>,
    /// Each one's method and full name, for its row.
    pub shown: HashMap<PathBuf, (String, String)>,
    /// The `tree_changes` those two are of.
    pub(super) seen: Option<u64>,
    pub bail: bool,
    /// Kept by scope in `App::run_options`.
    pub options: RunOptions,
    pub only_failures: bool,
    pub error: String,
    pub run: Option<RunState>,
}

impl RunnerView {
    pub fn setup(&self) -> RunSetup {
        RunSetup {
            paths: (self.order.iter().filter(|(_, on)| *on))
                .map(|(p, _)| p.clone())
                .collect(),
            data_path: self.data_path.clone(),
            iterations: self.iterations,
            delay_ms: self.delay_ms,
            bail: self.bail,
            options: self.options.clone(),
        }
    }
}

/// What a run starts from: the pane's settings, or for Run again the shown run's, which
/// the pane may have been changed from since.
#[derive(Clone, Default)]
pub struct RunSetup {
    /// The ticked requests in run order; loaded from disk as each run starts.
    pub paths: Vec<PathBuf>,
    pub data_path: String,
    pub iterations: usize,
    pub delay_ms: u64,
    /// Ends at the first failure (`RunPlan::bail`).
    pub bail: bool,
    pub options: RunOptions,
}

pub struct RunState {
    pub id: u64,
    pub started: Instant,
    pub finished: Option<Duration>,
    pub total: usize,
    /// At most MAX_RUN_ROWS, oldest first; the counters below cover the whole run.
    pub items: VecDeque<RunItem>,
    pub done: usize,
    pub failed: usize,
    /// Passed, run.
    pub tests: (usize, usize),
    pub setup: RunSetup,
    /// The row in `items` showing its saved response.
    pub open: Option<usize>,
    pub abort: tokio::task::AbortHandle,
}

/// Results the runner pane keeps: a data file of 100 000 rows would otherwise hold every
/// row in RAM and lay all of them out each frame.
pub const MAX_RUN_ROWS: usize = 1000;

impl RunState {
    pub fn running(&self) -> bool {
        self.finished.is_none()
    }

    /// Past MAX_RUN_ROWS the oldest passing row goes: failures are what's looked for.
    pub fn push(&mut self, item: RunItem) {
        self.done += 1;
        self.failed += usize::from(item.failed());
        self.tests.0 += item.tests.iter().filter(|t| t.passed).count();
        self.tests.1 += item.tests.len();
        self.items.push_back(item);
        if self.items.len() > MAX_RUN_ROWS {
            let oldest = self.items.iter().position(|i| !i.failed()).unwrap_or(0);
            self.items.remove(oldest);
            // The open row stays open as rows above it go, and closes with its own.
            self.open = (self.open.filter(|&o| o != oldest)).map(|o| o - usize::from(o > oldest));
        }
    }
}

/// The requests under `scope` with their methods, in tree order.
pub fn tree_requests(nodes: &[Node], scope: &Path) -> Vec<(PathBuf, String)> {
    pub fn walk(nodes: &[Node], scope: &Path, out: &mut Vec<(PathBuf, String)>) {
        for node in nodes {
            match node {
                Node::Folder { children, .. } => walk(children, scope, out),
                Node::Request { path, method, .. } if path.starts_with(scope) => {
                    out.push((path.clone(), method.clone()))
                }
                Node::Request { .. } => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, scope, &mut out);
    out
}

/// The runner's order: the `kept` requests still in the tree, as kept, then the tree's
/// other requests in its order, ticked.
pub fn run_order(tree: &[(PathBuf, String)], kept: &[(PathBuf, bool)]) -> Vec<(PathBuf, bool)> {
    let there: HashSet<&PathBuf> = tree.iter().map(|(p, _)| p).collect();
    let mut order: Vec<_> = (kept.iter())
        .filter(|(p, _)| there.contains(p))
        .cloned()
        .collect();
    let placed: HashSet<PathBuf> = order.iter().map(|(p, _)| p.clone()).collect();
    let new = tree.iter().filter(|(p, _)| !placed.contains(p));
    order.extend(new.map(|(p, _)| (p.clone(), true)));
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request moved or deleted since the order was set drops out of it; one added since
    /// joins at the end, ticked, so it isn't silently left out of the run.
    #[test]
    fn the_run_order_keeps_what_was_set_and_adds_new_requests_ticked() {
        let p = PathBuf::from;
        let tree = [("a", "GET"), ("b", "GET"), ("new", "POST")].map(|(n, m)| (p(n), m.into()));
        let kept = [(p("b"), false), (p("gone"), true), (p("a"), true)];
        let want = [(p("b"), false), (p("a"), true), (p("new"), true)];
        assert_eq!(run_order(&tree, &kept), want);
    }

    /// A long data-driven run keeps a bounded list, but the counts cover every row and
    /// no failure is pushed out by passes.
    #[test]
    fn a_long_run_keeps_its_failures_and_counts_everything() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut run = RunState {
            id: 0,
            started: Instant::now(),
            finished: None,
            total: 0,
            items: VecDeque::new(),
            done: 0,
            failed: 0,
            tests: (0, 0),
            setup: Default::default(),
            open: None,
            abort: rt.spawn(async {}).abort_handle(),
        };
        for i in 0..3 * MAX_RUN_ROWS {
            run.push(RunItem {
                iteration: i,
                name: "r".into(),
                method: "GET".into(),
                status: Ok((200, 1)),
                tests: vec![crate::script::TestResult {
                    name: "ok".into(),
                    passed: i % 100 != 0,
                    error: None,
                }],
                response: None,
            });
            if i == 100 {
                run.open = Some(run.items.len() - 1);
            }
        }
        // A row opened while the run goes on stays the one open as rows above it go.
        assert_eq!(run.items[run.open.unwrap()].iteration, 100);
        assert_eq!(run.items.len(), MAX_RUN_ROWS);
        assert_eq!((run.done, run.failed), (3 * MAX_RUN_ROWS, 30));
        assert_eq!(run.tests, (3 * MAX_RUN_ROWS - 30, 3 * MAX_RUN_ROWS));
        let failures = run.items.iter().filter(|i| i.failed()).count();
        assert_eq!(
            failures, 30,
            "the first failure, from row 0, is still there"
        );
        assert_eq!(run.items.back().unwrap().iteration, 3 * MAX_RUN_ROWS - 1);
    }
}
