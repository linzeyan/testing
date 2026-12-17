use std::path::{Path, PathBuf};

use apitool_core::model::{KeyValue, SortBy};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle};

use super::{click, click_id, draft, open, press, settle, show, type_into, workspace};
use crate::window::ApiWindow;

fn open_folder(
    view: &Entity<ApiWindow>,
    dir: &Path,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let dir = dir.to_path_buf();
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.wb.open_folder_editor(dir);
            v.sync(window, cx);
        })
    })
    .unwrap();
    settle(handle, cx);
}

/// Types a variable into the blank row of the folder page in front.
fn add_var(
    view: &Entity<ApiWindow>,
    key: &str,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let blank = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).field(None, 0));
    type_into(blank, key, handle, cx);
}

fn dirs(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<PathBuf> {
    view.read_with(cx, |v, _| {
        v.wb.folders.iter().map(|f| f.dir.clone()).collect()
    })
}

fn front(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<PathBuf> {
    view.read_with(cx, |v, _| v.wb.folder_editor().map(|e| e.dir.clone()))
}

fn shown(
    id: impl Into<gpui_kit::ElementId>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

/// Each folder or collection page is a chip of its own: opening another keeps the first,
/// unsaved edits included; its chip brings it back; opening it again adds no second;
/// closing one shows its neighbour.
#[gpui_kit::test]
fn folder_pages_open_side_by_side(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-chips", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let users = ws.create_folder(&api, "users").unwrap();
    let (handle, view) = open(ws, cx);
    open_folder(&view, &api, handle, cx);
    add_var(&view, "edited", handle, cx);
    open_folder(&view, &users, handle, cx);
    assert_eq!(dirs(&view, cx), [api.clone(), users.clone()]);
    assert_eq!(front(&view, cx), Some(users.clone()));
    click_id(("folder-chip", 0usize), handle, cx);
    let edited = view.read_with(cx, |v, _| {
        let ed = v.wb.folder_editor().unwrap();
        ed.folder != ed.saved
    });
    assert_eq!(front(&view, cx), Some(api.clone()));
    assert!(edited, "its edits kept");
    let rows = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).rows(cx));
    assert_eq!(rows[0].key, "edited", "the table shows the page in front");
    open_folder(&view, &users, handle, cx);
    assert_eq!(dirs(&view, cx).len(), 2, "one chip per folder");
    click_id(("folder-chip-close", 1usize), handle, cx);
    assert_eq!(dirs(&view, cx), std::slice::from_ref(&api));
    assert!(view.read_with(cx, |v, _| v.wb.folder_shown));
    assert_eq!(front(&view, cx), Some(api));
}

/// Saving a folder page writes what it edits and leaves the tree's sort as the tree last
/// set it. Its × asks before dropping edits, by turning Discard red; asked and then saved,
/// it asks again about later edits.
#[gpui_kit::test]
fn a_folder_page_saves_its_own_parts_and_asks_before_dropping_edits(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-save", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let (handle, view) = open(ws.clone(), cx);
    open_folder(&view, &api, handle, cx);
    let mut sorted = ws.load_folder(&api).unwrap();
    (sorted.sort, sorted.descending) = (SortBy::Name, true);
    ws.save_folder(&api, &sorted).unwrap();
    add_var(&view, "a", handle, cx);
    press("secondary-s", handle, cx);
    let saved = ws.load_folder(&api).unwrap();
    assert_eq!(saved.vars, [KeyValue::new("a", "")]);
    assert_eq!((saved.sort, saved.descending), (SortBy::Name, true));

    add_var(&view, "b", handle, cx);
    click_id(("folder-chip-close", 0usize), handle, cx);
    let asked = view.read_with(cx, |v, _| v.wb.folders[0].confirm_discard);
    assert!(asked);
    press("secondary-s", handle, cx);
    add_var(&view, "c", handle, cx);
    click_id(("folder-chip-close", 0usize), handle, cx);
    assert_eq!(dirs(&view, cx).len(), 1, "asked again, not closed");

    click("folder-discard", handle, cx);
    let (clean, rows) = view.read_with(cx, |v, cx| {
        let ed = v.wb.folder_editor().unwrap();
        (
            ed.folder == ed.saved,
            v.folder_ui.vars.read(cx).rows(cx).len(),
        )
    });
    assert!(clean);
    assert_eq!(rows, 2, "the table shows what's saved");
    click_id(("folder-chip-close", 0usize), handle, cx);
    assert!(dirs(&view, cx).is_empty(), "nothing to ask about");
}

/// While a folder page is in front, the keys act on it, not on the request behind:
/// Cmd+Enter sends nothing and Cmd+W closes the page, leaving the request's tab.
#[gpui_kit::test]
fn keys_act_on_the_folder_page_in_front(cx: &mut TestAppContext) {
    let (ws, path) = workspace("folder-keys", "http://127.0.0.1:1/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    open_folder(&view, &api, handle, cx);
    let focus = view.read_with(cx, |v, _| v.focus.clone());
    cx.update_window(handle.into(), |_, window, cx| window.focus(&focus, cx))
        .unwrap();
    press("secondary-enter", handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.pending.is_empty()),
        "nothing sent"
    );
    press("secondary-w", handle, cx);
    let (folders, tabs) = view.read_with(cx, |v, _| (v.wb.folders.len(), v.wb.tabs.len()));
    assert_eq!(folders, 0, "the page closed");
    assert_eq!(tabs, 1, "the request's tab stays");
}

/// The folder page's tabs stay put as its tabs change: a shorter tab moved them from
/// under the pointer.
#[gpui_kit::test]
fn the_folder_editor_stays_put_across_its_tabs(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-tabs", "https://example.test/users");
    let dir = ws.create_folder(&ws.collections(), "f").unwrap();
    let (handle, view) = open(ws, cx);
    open_folder(&view, &dir, handle, cx);
    let at = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.find(("folder-tab", 6usize)).bounds().origin
        })
        .unwrap()
    };
    let first = at(cx);
    for tab in [3usize, 4, 6, 1, 0] {
        click_id(("folder-tab", tab), handle, cx);
        assert_eq!(at(cx), first, "moved on tab {tab}");
    }
    let tab = view.read_with(cx, |v, _| v.wb.folder_editor().unwrap().tab);
    assert!(tab == apitool_core::workbench::tabs::FolderTab::Vars);
}

/// A crumb above the request opens its folder's page in place of the request; a header
/// set there and saved reaches the request inside at once, named as inherited.
#[gpui_kit::test]
fn a_folder_page_sets_what_its_requests_inherit(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-inherit", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let r = ws.create_request(&api, "r").unwrap();
    let (handle, view) = open(ws.clone(), cx);
    show(&view, r, handle, cx);
    click_id(("crumb", 0usize), handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.folder_shown));
    assert!(!shown("send", handle, cx), "in place of the request");
    click_id(("folder-tab", 2usize), handle, cx);
    let key = view.read_with(cx, |v, cx| v.folder_ui.headers.read(cx).field(None, 0));
    type_into(key, "X-Team", handle, cx);
    let value = view.read_with(cx, |v, cx| v.folder_ui.headers.read(cx).field(Some(0), 1));
    type_into(value, "red", handle, cx);
    click("folder-save", handle, cx);
    let saved = ws.load_folder(&api).unwrap();
    assert_eq!(saved.scope.headers, [KeyValue::new("X-Team", "red")]);
    click_id(("folder-chip-close", 0usize), handle, cx);
    assert!(shown("send", handle, cx), "the request is back");
    let inherited = draft(&view, cx).inherited.headers;
    assert!(
        inherited
            .iter()
            .any(|(_, kv)| kv.key == "X-Team" && kv.value == "red"),
        "{inherited:?}"
    );
}

/// Each crumb above a request leads to its folder's page.
#[gpui_kit::test]
fn the_breadcrumb_leads_to_the_folders_above(cx: &mut TestAppContext) {
    let (ws, _) = workspace("crumbs", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let users = ws.create_folder(&api, "users").unwrap();
    let get = ws.create_request(&users, "get user").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, get, handle, cx);
    click_id(("crumb", 1usize), handle, cx);
    assert_eq!(front(&view, cx), Some(users));
}
