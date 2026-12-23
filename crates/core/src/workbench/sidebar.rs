//! What the sidebar's tree and the tab strip do with clicks, drags and their menus,
//! whichever toolkit draws them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::i18n::tf;
use crate::model::SortBy;
use crate::store;
use crate::workbench::Workbench;
use crate::workbench::editor::Format;
use crate::workbench::open::Tab;
use crate::workbench::switcher::outermost;

/// A tree row as laid out: where a drop lands, and the order Shift+click picks in.
pub struct TreeRow {
    pub path: PathBuf,
    pub top: f32,
    pub bottom: f32,
    /// For a folder, whether it's open.
    pub folder: Option<bool>,
}

/// Where what's held over the tree would go.
#[derive(Debug, PartialEq, Clone)]
pub enum DropAt {
    Into(PathBuf),
    /// Next to that row: after it, else before.
    Beside(PathBuf, bool),
}

impl DropAt {
    /// The folder it lands in.
    pub fn dir<'a>(&'a self, root: &'a Path) -> &'a Path {
        match self {
            DropAt::Into(dir) => dir,
            DropAt::Beside(target, _) => target.parent().unwrap_or(root),
        }
    }
}

/// Where something held at height `y` goes: beside a request by its nearer half; beside a
/// folder over its top quarter (or the bottom one, when closed), else into it; below every
/// row, into `root`. Rows reach halfway into the spacing between them, so there's no gap
/// where a drop does nothing.
pub fn drop_at(rows: &[TreeRow], y: f32, gap: f32, root: &Path) -> Option<DropAt> {
    if rows.first().is_some_and(|r| y < r.top - gap / 2.0) {
        return None;
    }
    let Some(row) = rows.iter().find(|r| y < r.bottom + gap / 2.0) else {
        return Some(DropAt::Into(root.to_owned()));
    };
    let f = (y - row.top) / (row.bottom - row.top);
    let path = row.path.clone();
    Some(match row.folder {
        None => DropAt::Beside(path, f >= 0.5),
        Some(_) if f < 0.25 => DropAt::Beside(path, false),
        Some(false) if f > 0.75 => DropAt::Beside(path, true),
        Some(_) => DropAt::Into(path),
    })
}

/// A folder can't go inside itself.
pub fn can_drop(held: &[PathBuf], at: &DropAt, root: &Path) -> bool {
    let dir = at.dir(root);
    !held.iter().any(|h| dir.starts_with(h))
}

/// The tab strip's menu, for the tab it was opened on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabMenu {
    Duplicate,
    Others,
    Right,
    All,
    Reopen,
}

impl<I, U> Workbench<I, U> {
    /// Ctrl+click: in or out of the picked rows. The open request was the one picked so far.
    pub fn pick(&mut self, path: PathBuf) {
        let open = self.open.as_ref().map(|o| o.path.clone());
        if self.tree_picked.is_empty()
            && let Some(open) = open.filter(|o| *o != path)
        {
            self.tree_picked.push(open);
        }
        match self.tree_picked.iter().position(|p| *p == path) {
            Some(i) => drop(self.tree_picked.remove(i)),
            None => self.tree_picked.push(path),
        }
    }

    /// Shift+click: the requests from the last picked (or the open one) to `path`, in the
    /// order of `rows`.
    pub fn pick_to(&mut self, path: PathBuf, rows: &[TreeRow]) {
        let open = self.open.as_ref().map(|o| o.path.clone());
        let anchor = self.tree_picked.last().cloned().or(open);
        let at = |p: &Path| rows.iter().position(|r| r.path == p);
        self.tree_picked = match anchor.as_deref().and_then(at).zip(at(&path)) {
            // Requests only: a folder in between would take all it holds along.
            Some((a, b)) => (rows[a.min(b)..=a.max(b)].iter())
                .filter(|r| r.folder.is_none())
                .map(|r| r.path.clone())
                .collect(),
            None => vec![path],
        };
        // Last stays the anchor for the next Shift+click.
        if let Some(anchor) = anchor.filter(|a| self.tree_picked.contains(a)) {
            self.tree_picked.retain(|p| *p != anchor);
            self.tree_picked.push(anchor);
        }
    }

    /// What a drag starting on `path` holds: the picked rows when it's one of them, in the
    /// tree's order so they land in it, else the row alone.
    pub fn held(&self, path: &Path, rows: &[TreeRow]) -> Vec<PathBuf> {
        match self.tree_picked.iter().any(|p| p == path) {
            true => self.held_picks(rows),
            false => vec![path.to_owned()],
        }
    }

    /// The picked rows in their order, without what's inside another of them.
    pub fn held_picks(&self, rows: &[TreeRow]) -> Vec<PathBuf> {
        let picked: HashSet<&PathBuf> = self.tree_picked.iter().collect();
        let picked = rows.iter().filter(|r| picked.contains(&r.path));
        outermost(&picked.map(|r| r.path.clone()).collect::<Vec<_>>())
    }

    /// Moves what was held to where it was dropped; tabs follow. Gives each move made, from
    /// and to, for what a toolkit keeps by path.
    pub fn drop_held(&mut self, held: Vec<PathBuf>, at: DropAt) -> Vec<(PathBuf, PathBuf)> {
        let mut moves = Vec::new();
        match at {
            DropAt::Into(folder) => {
                for p in held {
                    let moved = self.ws.move_into(&p, &folder);
                    moves.push((p, moved));
                }
            }
            DropAt::Beside(mut target, mut after) => {
                for p in held {
                    let moved = self.ws.place(&p, &target, after);
                    // Each goes after the one before, so they keep their order.
                    if let Ok(new) = &moved {
                        (target, after) = (new.clone(), true);
                    }
                    moves.push((p, moved));
                }
            }
        }
        self.moved(moves)
    }

    /// After a drag and drop in the tree, with where each went; a reorder in place keeps
    /// the path.
    fn moved(&mut self, moves: Vec<(PathBuf, Result<PathBuf, String>)>) -> Vec<(PathBuf, PathBuf)> {
        let (mut last, mut followed, mut errors) = (None, Vec::new(), Vec::new());
        for (path, result) in moves {
            match result {
                Ok(new) => {
                    if new != path {
                        self.follow_move(&path, &new);
                        followed.push((path, new.clone()));
                    }
                    last = Some(new);
                }
                Err(e) => errors.push(e),
            }
        }
        self.tree_picked.clear();
        if let Some(new) = last {
            let count = followed.len();
            if count == 1 {
                self.status = tf("Moved to \"{}\"", &[&self.ws.display_name(&new)]);
            } else if count > 1 {
                let dir = new
                    .parent()
                    .map(|d| self.ws.display_name(d))
                    .unwrap_or_default();
                self.status = tf("Moved {} items to \"{}\"", &[&count, &dir]);
            }
            self.reload();
            self.save_state();
            self.reveal = Some(new);
        }
        if !errors.is_empty() {
            self.fail(errors.join("; "));
        }
        followed
    }

    /// What the Delete dialog asks, and the items it lists when there are several.
    pub fn delete_question(&self, paths: &[PathBuf]) -> (String, Vec<String>) {
        let what = match paths {
            [path] if !store::is_request(path) => tf(
                "Delete the folder \"{}\" and everything in it?",
                &[&self.name_of(path)],
            ),
            [path] => tf("Delete the request \"{}\"?", &[&self.name_of(path)]),
            _ if paths.iter().all(|p| store::is_request(p)) => {
                tf("Delete these {} requests?", &[&paths.len()])
            }
            _ => tf(
                "Delete these {} items, folders with everything in them?",
                &[&paths.len()],
            ),
        };
        let mut lines = Vec::new();
        if paths.len() > 1 {
            const SHOWN: usize = 8;
            for path in paths.iter().take(SHOWN) {
                let slash = if store::is_request(path) { "" } else { "/" };
                lines.push(format!("• {}{slash}", self.name_of(path)));
            }
            if paths.len() > SHOWN {
                lines.push(tf("… and {} more", &[&(paths.len() - SHOWN)]));
            }
        }
        (what, lines)
    }

    /// The Delete dialog confirmed: the files go, and their tabs close without asking.
    pub fn delete_paths(&mut self, paths: &[PathBuf]) {
        self.dialog = None;
        let mut deleted = Vec::new();
        for path in outermost(paths) {
            match self.ws.delete(&path) {
                Ok(()) => deleted.push(path),
                Err(e) => self.fail(e),
            }
        }
        let active = self.open.as_ref().map(|o| o.path.clone());
        let gone = |p: &Path| deleted.iter().any(|d| p.starts_with(d));
        self.tabs
            .retain(|t| !gone(&t.path) || Some(&t.path) == active.as_ref());
        if let Some(i) = active.filter(|p| gone(p)).and_then(|p| self.tab_index(&p)) {
            self.drop_tab(i);
        }
        self.tree_picked.clear();
        if self.tree_folder.as_deref().is_some_and(gone) {
            self.tree_folder = None;
        }
        self.save_state();
        self.reload();
    }

    /// How a folder lists its requests.
    pub fn sort_folder(&mut self, dir: &Path, by: SortBy, descending: bool) {
        let sorted = self.ws.load_folder(dir).and_then(|mut f| {
            (f.sort, f.descending) = (by, descending);
            self.ws.save_folder(dir, &f)
        });
        match sorted {
            Ok(()) => self.reload(),
            Err(e) => self.fail(e),
        }
    }

    /// The menu's "Open in new tab": a normal tab, the one shown kept even as a preview.
    pub fn open_new(&mut self, path: PathBuf) {
        // Its tab first, as reopen_tab does: activate would reuse a preview tab.
        if self.tab_index(&path).is_none() {
            let shown = (self.open.as_ref()).and_then(|o| self.tab_index(&o.path));
            let at = shown.map_or(self.tabs.len(), |i| i + 1);
            self.tabs.insert(at, Tab::new(path.clone(), false));
        }
        self.tree_picked.clear();
        self.activate(path, true);
    }

    /// The tab menu's item, picked on tab `i`.
    pub fn tab_menu(&mut self, i: usize, menu: TabMenu) {
        let Some(tab) = self.tabs.get(i) else {
            return;
        };
        let path = tab.path.clone();
        let paths = self.tabs.iter().map(|t| t.path.clone());
        let paths: Vec<PathBuf> = match menu {
            TabMenu::Duplicate => return self.duplicate(&path),
            TabMenu::Reopen => return self.reopen_tab(),
            TabMenu::Others => paths.filter(|p| *p != path).collect(),
            TabMenu::Right => paths.skip(i + 1).collect(),
            TabMenu::All => paths.collect(),
        };
        self.close_tabs(paths);
    }

    /// For Postman's Import > Raw text: the text to put on the clipboard, the status saying
    /// what it holds (or why there's none).
    pub fn copy_as(&mut self, dir: &Path, format: Format) -> Option<String> {
        let (file, _) = format.file("API");
        let vars = (&self.globals, &self.vars, self.active_env.as_deref());
        match format.text(&self.ws, dir, Path::new(&file), vars) {
            Ok((text, left)) => {
                self.status = tf("Copied as {}{}", &[&format.name(), &left]);
                Some(text)
            }
            Err(e) => {
                self.status = e;
                None
            }
        }
    }

    /// The file name Export offers for `dir`, and its file type's filter.
    pub fn export_file(
        &self,
        dir: &Path,
        format: Format,
    ) -> (String, (&'static str, &'static [&'static str])) {
        let name = match dir == self.ws.collections() {
            true => "API".to_owned(),
            false => store::unescape_name(&dir.file_name().unwrap_or_default().to_string_lossy()),
        };
        format.file(&name)
    }

    /// What F2 and Delete are for: the folder last clicked, while the tree has the focus,
    /// else the open request.
    pub fn tree_target(&self, tree_focused: bool) -> Option<PathBuf> {
        let folder = self.tree_folder.clone().filter(|_| tree_focused);
        // Else what's in front: the folder page shown, not the request behind it.
        let page = self.folder_editor().filter(|_| self.folder_shown);
        folder
            .or_else(|| page.map(|ed| ed.dir.clone()))
            .or_else(|| self.open.as_ref().map(|o| o.path.clone()))
    }

    /// Asks before deleting what the tree's Delete key is for: the picked rows, else (only
    /// while the tree has the focus) the row the tree is at.
    pub fn ask_delete(&mut self, tree_focused: bool) {
        let doomed = match self.tree_picked.is_empty() {
            true => (self.tree_target(tree_focused))
                .filter(|_| tree_focused)
                .map(|p| vec![p]),
            false => Some(self.tree_picked.clone()),
        };
        if let Some(doomed) = doomed
            && self.dialog.is_none()
            && self.env_editor.is_none()
        {
            self.dialog = Some(crate::workbench::dialogs::Dialog::Delete(doomed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every height over the tree lands somewhere: the spacing between rows belongs to the
    /// rows beside it (a drop there did nothing), a folder takes what's dropped on its
    /// middle, and below the last row is the top level.
    #[test]
    fn every_height_over_the_tree_has_a_drop_target() {
        let root = Path::new("/c");
        let row = |name: &str, top: f32, folder| TreeRow {
            path: root.join(name),
            top,
            bottom: top + 20.0,
            folder,
        };
        let rows = [
            row("a.toml", 0.0, None),
            row("f", 24.0, Some(false)),
            row("b.toml", 48.0, None),
        ];
        let at = |y| drop_at(&rows, y, 4.0, root);
        let beside = |name: &str, after| Some(DropAt::Beside(root.join(name), after));
        assert_eq!(at(-3.0), None, "above the tree");
        assert_eq!(at(5.0), beside("a.toml", false));
        assert_eq!(at(15.0), beside("a.toml", true));
        assert_eq!(at(21.5), beside("a.toml", true), "the gap under a");
        assert_eq!(at(23.0), beside("f", false), "the gap over f");
        assert_eq!(at(34.0), Some(DropAt::Into(root.join("f"))));
        assert_eq!(at(43.0), beside("f", true), "the bottom of a closed folder");
        assert_eq!(at(200.0), Some(DropAt::Into(root.to_owned())));
    }
}
