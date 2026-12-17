//! The requests open in the window's tab bar, and what a background tab keeps.

use std::path::PathBuf;

use crate::model::Request;
use crate::workbench::response::Shown;
use crate::workbench::tasks::LoadView;
use crate::workbench::text::leaf_name;

/// `U` is one text field's undo history, as the toolkit keeps it.
pub struct Open<U> {
    pub path: PathBuf,
    pub saved: Request,
    pub draft: Request,
    /// Its text fields' undo history while it's in the background.
    pub undo: Vec<U>,
}

impl<U> Open<U> {
    pub fn name(&self) -> String {
        match self.saved.name.is_empty() {
            true => leaf_name(&self.path),
            false => self.saved.name.clone(),
        }
    }
    pub fn dirty(&self) -> bool {
        !self.saved.same_as(&self.draft)
    }
}

/// One request in the tab bar. The active tab's request, response and load test live
/// in `App::open`/`response`/`load`, so the editor code stays single-request.
pub struct Tab<I, U> {
    pub path: PathBuf,
    /// Opened by a plain click in the tree: the next click there reuses this tab instead
    /// of adding one. Editing or double-clicking keeps it.
    pub preview: bool,
    /// Background tabs only; also `None` for tabs restored at startup and not shown yet,
    /// unless quitting left unsaved edits in them (`App::restore_drafts`).
    pub parked: Option<Parked<I, U>>,
}

impl<I, U> Tab<I, U> {
    pub fn new(path: PathBuf, preview: bool) -> Self {
        Self {
            path,
            preview,
            parked: None,
        }
    }
}

pub struct Parked<I, U> {
    pub open: Open<U>,
    pub response: Option<Shown<I>>,
    /// The response was over `MAX_PARKED_RESPONSE` and wasn't kept.
    pub dropped: bool,
    pub load: Option<LoadView>,
}

/// What a background tab's response may hold; ten tabs of 16 MiB bodies would be more
/// RAM than the VDI has free.
pub const MAX_PARKED_RESPONSE: usize = 1 << 20;

impl<I, U> Parked<I, U> {
    pub fn keep(&mut self, shown: Option<Shown<I>>) {
        let size = |s: &Shown<I>| match &s.result {
            Ok(view) => view.text.len(),
            Err(e) => e.len(),
        };
        self.dropped = shown
            .as_ref()
            .is_some_and(|s| size(s) > MAX_PARKED_RESPONSE);
        self.response = shown.filter(|_| !self.dropped);
    }
}
