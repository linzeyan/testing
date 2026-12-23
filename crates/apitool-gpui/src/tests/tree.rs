use std::path::{Path, PathBuf};
use std::time::Duration;

use apitool_core::workbench::dialogs::{Dialog, NameKind};
use gpui_kit::base::Root;
use gpui_kit::test::TestEventExt as _;
use gpui_kit::{Entity, Modifiers, MouseButton, Pixels, Point, TestAppContext, WindowHandle, px};

use super::*;
use crate::window::ApiWindow;

fn row_center(ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) -> Point<Pixels> {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find(("row", ix)).bounds().center()
    })
    .unwrap()
}

fn row_top(ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) -> Point<Pixels> {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let b = window.find(("row", ix)).bounds();
        gpui_kit::point(b.center().x, b.top() + px(2.))
    })
    .unwrap()
}

fn drag(
    from: Point<Pixels>,
    to: Point<Pixels>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    cx.update_window(handle.into(), |_, window, cx| window.drag(from, to, cx))
        .unwrap();
    settle(handle, cx);
}

fn click_row(ix: usize, m: Modifiers, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click_with_modifiers(("row", ix), m, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn right_click_row(ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.right_click(("row", ix), cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn cmd(cx: &mut TestAppContext) -> Modifiers {
    cx.update(|cx| Modifiers::secondary_key(cx))
}

fn picked(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<String> {
    view.read_with(cx, |v, _| {
        v.wb.tree_picked.iter().map(|p| v.wb.name_of(p)).collect()
    })
}

/// The names in `dir` as the tree lists them.
fn order(view: &Entity<ApiWindow>, dir: &Path, cx: &mut TestAppContext) -> Vec<String> {
    view.read_with(cx, |v, _| {
        let tree = v.wb.ws.tree();
        let nodes = match dir == v.wb.ws.collections() {
            true => &tree[..],
            false => apitool_core::docs::find(&tree, dir).unwrap(),
        };
        nodes.iter().map(|n| v.wb.name_of(n.path())).collect()
    })
}

fn tabs(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<PathBuf> {
    view.read_with(cx, |v, _| {
        v.wb.tabs.iter().map(|t| t.path.clone()).collect()
    })
}

/// Right-clicking is easy to miss: a hovered row shows a `⋯` that opens the same menu,
/// and reaching for it doesn't hide it.
#[gpui_kit::test]
fn a_hovered_tree_row_offers_its_menu_without_a_right_click(cx: &mut TestAppContext) {
    let (ws, path) = workspace("tree-more", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    let more = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.try_find(("tree-more", 0usize)).is_some()
        })
        .unwrap()
    };
    assert!(!more(cx), "only shown while hovered");
    cx.update_window(handle.into(), |_, window, cx| {
        window.hover(("row", 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(more(cx));
    cx.update_window(handle.into(), |_, window, cx| {
        window.hover(("tree-more", 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(more(cx), "reaching for it keeps it");
    click_id(("tree-more", 0usize), handle, cx);
    click_label("Rename", handle, cx);
    let renaming = view.read_with(cx, |v, _| {
        matches!(&v.wb.dialog, Some(Dialog::Name { kind: NameKind::Rename(p), .. }) if *p == path)
    });
    assert!(renaming);
    // A click on ⋯ is no click on the row: the request didn't open.
    assert!(view.read_with(cx, |v, _| v.wb.open.is_none()));
}

/// A row's menu starts with what the row is mostly for: a request's with Open in new tab,
/// which keeps the tab shown beside the new one, even a preview the next click would have
/// reused; a folder's with what can be made in it.
#[gpui_kit::test]
fn a_row_menu_starts_with_what_the_row_is_for(cx: &mut TestAppContext) {
    let (ws, a) = workspace("row-menus", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let b = ws.create_request(&ws.collections(), "b").unwrap();
    let (handle, view) = open(ws, cx);
    let top = |label: &str, cx: &mut TestAppContext| {
        use gpui_kit::test::TestQueryExt as _;
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window
                .find_all_by_label(label)
                .last()
                .unwrap()
                .bounds()
                .top()
        })
        .unwrap()
    };
    right_click_row(row(&view, "api", cx), handle, cx);
    assert!(top("New request", cx) < top("Rename", cx));
    click_label("New folder", handle, cx);
    let asked = view.read_with(cx, |v, _| {
        matches!(&v.wb.dialog, Some(Dialog::Name { kind: NameKind::NewFolder(p), .. }) if *p == api)
    });
    assert!(asked, "a folder in the folder");
    press("escape", handle, cx);

    click_row(row(&view, "users", cx), Modifiers::none(), handle, cx);
    right_click_row(row(&view, "b", cx), handle, cx);
    assert!(top("Open in new tab", cx) < top("Rename", cx));
    click_label("Open in new tab", handle, cx);
    let shown = view.read_with(cx, |v, _| {
        let tabs: Vec<_> = (v.wb.tabs.iter())
            .map(|t| (t.path.clone(), t.preview))
            .collect();
        (tabs, v.wb.open.as_ref().map(|o| o.path.clone()))
    });
    assert_eq!(shown, (vec![(a, true), (b.clone(), false)], Some(b)));
}

/// A rename is the name from then on: the tab open on that request holds it too, so
/// saving the tab, unsaved edits and all, doesn't put the old name back.
#[gpui_kit::test]
fn a_renamed_request_keeps_its_name_when_its_tab_is_saved(cx: &mut TestAppContext) {
    let (ws, path) = workspace("rename-save", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    paste_url(&view, "http://edited.test", handle, cx);
    right_click_row(0, handle, cx);
    click_label("Rename", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("secondary-a", cx);
        window.input("renamed", cx);
    })
    .unwrap();
    press("enter", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()), "renamed");
    assert_eq!(rows(&view, cx), ["renamed"]);
    press("secondary-s", handle, cx);
    let saved = view.read_with(cx, |v, _| v.wb.ws.load_request(&path).unwrap());
    assert_eq!(
        (saved.name.as_str(), saved.url.as_str()),
        ("renamed", "http://edited.test")
    );
}

/// Duplicate copies what's saved, like Postman: unsaved edits stay in the original's tab,
/// and the copy opens beside it.
#[gpui_kit::test]
fn duplicate_opens_a_copy_of_what_is_saved(cx: &mut TestAppContext) {
    let (ws, path) = workspace("duplicate", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    paste_url(&view, "http://unsaved.test", handle, cx);
    right_click_row(0, handle, cx);
    click_label("Duplicate", handle, cx);
    let (name, url, tabs, kept) = view.read_with(cx, |v, _| {
        let open = v.wb.open.as_ref().unwrap();
        let kept = (v.wb.tabs[0].parked.as_ref())
            .is_some_and(|p| p.open.draft.url == "http://unsaved.test");
        (
            v.wb.name_of(&open.path),
            open.draft.url.clone(),
            v.wb.tabs.len(),
            kept,
        )
    });
    assert_eq!(
        (name.as_str(), url.as_str()),
        ("users copy", "https://example.test/users")
    );
    assert_eq!(tabs, 2);
    assert!(kept, "the original keeps its edits");
    assert!(rows(&view, cx).contains(&"users copy".to_owned()));
}

/// Delete asks first; confirmed, the request's file goes and its tab closes.
#[gpui_kit::test]
fn the_row_menu_deletes_after_asking(cx: &mut TestAppContext) {
    let (ws, path) = workspace("delete", "https://example.test/users");
    let other = ws.create_request(&ws.collections(), "kept").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    right_click_row(row(&view, "users", cx), handle, cx);
    click_label("Delete", handle, cx);
    let asked = view.read_with(
        cx,
        |v, _| matches!(&v.wb.dialog, Some(Dialog::Delete(p)) if *p == [path.clone()]),
    );
    assert!(asked);
    press("escape", handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.ws.exists(&path)),
        "Escape keeps it"
    );
    right_click_row(row(&view, "users", cx), handle, cx);
    click_label("Delete", handle, cx);
    click("delete-confirm", handle, cx);
    let (gone, kept) = view.read_with(cx, |v, _| (!v.wb.ws.exists(&path), v.wb.ws.exists(&other)));
    assert!(gone && kept);
    assert!(tabs(&view, cx).is_empty());
    assert_eq!(rows(&view, cx), ["kept"]);
}

/// A folder copies itself, or exports to a file, in each format, from submenus: Copy as
/// puts OpenAPI on the clipboard and says what it left out; Export writes where the save
/// dialog says.
#[gpui_kit::test]
fn a_folder_copies_or_exports_itself_in_each_format(cx: &mut TestAppContext) {
    let (ws, _) = workspace("export", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let get = apitool_core::model::Request {
        url: "https://api.test/users/:id".into(),
        ..Default::default()
    };
    ws.save_request(&api.join("get user.toml"), &get).unwrap();
    let live = apitool_core::model::Request {
        method: "WS".into(),
        url: "wss://api.test/live".into(),
        ..Default::default()
    };
    ws.save_request(&api.join("live.toml"), &live).unwrap();
    let (handle, view) = open(ws, cx);
    right_click_row(row(&view, "api", cx), handle, cx);
    click_label("Copy as", handle, cx);
    click_label("OpenAPI", handle, cx);
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .unwrap_or_default();
    assert!(copied.starts_with("openapi: 3.1.0\n"), "{copied}");
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    assert!(
        status.starts_with("Copied as OpenAPI; left out 1"),
        "{status}"
    );

    let dir = std::env::temp_dir().join(format!("apitool-gpui-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let to = dir.join("api.yaml");
    right_click_row(row(&view, "api", cx), handle, cx);
    click_label("Export", handle, cx);
    click_label("OpenAPI…", handle, cx);
    let offered = to.clone();
    cx.simulate_new_path_selection(move |_| Some(offered));
    settle(handle, cx);
    let written = std::fs::read_to_string(&to).unwrap_or_default();
    assert!(written.starts_with("openapi: 3.1.0\n"), "{written}");
}

/// Dragging a request onto a folder moves it there, its tab and unsaved edits following;
/// the space under the rows is the top level.
#[gpui_kit::test]
fn dragging_in_the_tree_moves_requests_and_their_tabs_follow(cx: &mut TestAppContext) {
    let (ws, path) = workspace("drag", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    paste_url(&view, "http://unsaved.test", handle, cx);
    let from = row_center(row(&view, "users", cx), handle, cx);
    let to = row_center(row(&view, "api", cx), handle, cx);
    drag(from, to, handle, cx);
    let moved = api.join(path.file_name().unwrap());
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    assert!(
        view.read_with(cx, |v, _| v.wb.ws.exists(&moved)),
        "{status}"
    );
    assert_eq!(tabs(&view, cx), [moved]);
    assert_eq!(draft(&view, cx).url, "http://unsaved.test");
    // Shown where it went.
    assert_eq!(rows(&view, cx), ["api", "users"]);

    let from = row_center(row(&view, "users", cx), handle, cx);
    drag(from, gpui_kit::point(from.x, px(700.)), handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.ws.exists(&path)));
    assert_eq!(tabs(&view, cx), [path]);
}

/// Dropped on a row's upper or lower edge, a request goes before or after it; on a
/// folder's top edge, before the folder rather than into it.
#[gpui_kit::test]
fn dragging_onto_a_row_edge_arranges_the_tree(cx: &mut TestAppContext) {
    let (ws, _) = workspace("arrange", "https://example.test/users");
    let top = ws.collections();
    ws.create_folder(&top, "api").unwrap();
    ws.create_request(&top, "b").unwrap();
    let (handle, view) = open(ws, cx);
    assert_eq!(order(&view, &top, cx), ["api", "b", "users"]);
    let from = row_center(row(&view, "users", cx), handle, cx);
    let to = row_top(row(&view, "b", cx), handle, cx);
    drag(from, to, handle, cx);
    assert_eq!(order(&view, &top, cx), ["api", "users", "b"]);
    let from = row_center(row(&view, "b", cx), handle, cx);
    let to = row_top(row(&view, "api", cx), handle, cx);
    drag(from, to, handle, cx);
    assert_eq!(order(&view, &top, cx), ["b", "api", "users"]);
}

/// Cmd+click and Shift+click pick several requests; dragging one of them takes them all,
/// in the tree's order, and their menu deletes them together.
#[gpui_kit::test]
fn picked_requests_move_and_delete_together(cx: &mut TestAppContext) {
    let (ws, _) = workspace("pick", "https://example.test/users");
    let top = ws.collections();
    let api = ws.create_folder(&top, "api").unwrap();
    for name in ["a", "b", "c", "d"] {
        ws.create_request(&top, name).unwrap();
    }
    let (handle, view) = open(ws, cx);
    let shift = Modifiers::shift();
    click_row(row(&view, "a", cx), Modifiers::none(), handle, cx);
    // The open request is the first one picked.
    click_row(row(&view, "c", cx), cmd(cx), handle, cx);
    assert_eq!(picked(&view, cx), ["a", "c"]);
    // From the last picked to here, requests only.
    click_row(row(&view, "d", cx), shift, handle, cx);
    assert_eq!(picked(&view, cx), ["d", "c"]);
    click_row(row(&view, "b", cx), cmd(cx), handle, cx);
    click_row(row(&view, "d", cx), cmd(cx), handle, cx);
    assert_eq!(picked(&view, cx), ["c", "b"]);
    let from = row_center(row(&view, "c", cx), handle, cx);
    let to = row_center(row(&view, "api", cx), handle, cx);
    drag(from, to, handle, cx);
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    assert_eq!(order(&view, &api, cx), ["b", "c"], "{status}");
    assert_eq!(order(&view, &top, cx), ["api", "a", "d", "users"]);
    assert!(picked(&view, cx).is_empty());

    click_row(row(&view, "b", cx), Modifiers::none(), handle, cx);
    click_row(row(&view, "c", cx), cmd(cx), handle, cx);
    right_click_row(row(&view, "c", cx), handle, cx);
    click_label("Delete 2 items", handle, cx);
    click("delete-confirm", handle, cx);
    assert!(order(&view, &api, cx).is_empty());
    assert!(tabs(&view, cx).iter().all(|t| !t.starts_with(&api)));
}

/// Delete, or ⌘⌫ on a Mac keyboard, asks to delete the picked rows as their menu does;
/// in a text field the key stays with the text.
#[gpui_kit::test]
fn the_delete_key_deletes_the_picked_rows_but_not_while_typing(cx: &mut TestAppContext) {
    let (ws, _) = workspace("delete-key", "https://example.test/users");
    let top = ws.collections();
    let paths: Vec<PathBuf> = (["a", "b", "c"].iter())
        .map(|n| ws.create_request(&top, n).unwrap())
        .collect();
    let (handle, view) = open(ws, cx);
    click_row(row(&view, "a", cx), Modifiers::none(), handle, cx);
    click_row(row(&view, "b", cx), cmd(cx), handle, cx);
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", url), cx)
    })
    .unwrap();
    settle(handle, cx);
    press("delete", handle, cx);
    let asked = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.dialog.is_some());
    assert!(!asked(cx), "typing in the URL, not deleting");
    let focus = view.read_with(cx, |v, _| v.focus.clone());
    cx.update_window(handle.into(), |_, window, cx| window.focus(&focus, cx))
        .unwrap();
    press("delete", handle, cx);
    let doomed = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::Delete(p)) => p.clone(),
        _ => Vec::new(),
    });
    assert_eq!(doomed.len(), 2);
    click("delete-confirm", handle, cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert!(!ws.exists(&paths[0]) && !ws.exists(&paths[1]) && ws.exists(&paths[2]));
    click_row(row(&view, "c", cx), cmd(cx), handle, cx);
    press("secondary-backspace", handle, cx);
    let doomed = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::Delete(p)) => p.clone(),
        _ => Vec::new(),
    });
    assert_eq!(doomed, &paths[2..]);
}

/// Every picked row worked out what a drag of them all would take, over the whole tree:
/// 500 picked of 5,000 didn't draw a frame in two minutes.
#[gpui_kit::test]
fn regression_fb20261223d_picking_many_rows_keeps_the_window_going(cx: &mut TestAppContext) {
    let (ws, _) = workspace("many-picked", "https://example.test/users");
    let made: Vec<PathBuf> = (0..1500)
        .map(|i| {
            let name = format!("r{i:04}");
            ws.create_request(&ws.collections(), &name).unwrap()
        })
        .collect();
    let (handle, view) = open(ws, cx);
    let frame = |cx: &mut TestAppContext| {
        let t = std::time::Instant::now();
        cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        t.elapsed()
    };
    frame(cx);
    let one = frame(cx);
    view.update(cx, |v, _| v.wb.tree_picked = made[..500].to_vec());
    let many = frame(cx);
    assert!(
        many < one * 10 + Duration::from_millis(100),
        "a frame took {many:?}, {one:?} with none picked"
    );
}

/// The bottom request of a long tree reaches a folder at the top: held near the tree's
/// top edge, the tree scrolls up until the folder is in view.
#[gpui_kit::test]
fn a_drag_held_near_the_edge_scrolls_to_a_far_folder(cx: &mut TestAppContext) {
    let (ws, _) = workspace("far", "https://example.test/users");
    let top = ws.collections();
    let api = ws.create_folder(&top, "api").unwrap();
    let made: Vec<PathBuf> = (0..60)
        .map(|i| ws.create_request(&top, &format!("r{i:02}")).unwrap())
        .collect();
    let last = made[59].clone();
    let (handle, view) = open(ws, cx);
    let bottom = row(&view, "r59", cx);
    view.update(cx, |v, cx| {
        v.tree.update(cx, |t, _| {
            t.scroll_to_item(bottom, gpui_kit::ScrollStrategy::Bottom)
        })
    });
    settle(handle, cx);
    let api_row = row(&view, "api", cx);
    let in_view = |cx: &mut TestAppContext| {
        let list = view.read_with(cx, |v, cx| v.tree_rows(cx).1);
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window
                .try_find(("row", api_row))
                .is_some_and(|r| r.bounds().top() >= list.top())
        })
        .unwrap()
    };
    assert!(!in_view(cx), "the folder starts out of view");
    let from = row_center(bottom, handle, cx);
    let list = view.read_with(cx, |v, cx| v.tree_rows(cx).1);
    let edge = gpui_kit::point(from.x, list.top() + px(8.));
    cx.update_window(handle.into(), |_, window, cx| {
        window.pointer_move(from, None, cx);
        window.pointer_down(from, MouseButton::Left, cx);
        window.pointer_move(
            from - gpui_kit::point(px(0.), px(12.)),
            Some(MouseButton::Left),
            cx,
        );
        window.pointer_move(edge, Some(MouseButton::Left), cx);
    })
    .unwrap();
    // Held still: no more moves, the tree goes on scrolling by itself.
    for _ in 0..400 {
        if in_view(cx) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(16));
        settle(handle, cx);
    }
    assert!(in_view(cx), "never scrolled to the folder");
    let to = row_center(api_row, handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.pointer_move(to, Some(MouseButton::Left), cx);
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .unwrap();
    settle(handle, cx);
    let moved = api.join(last.file_name().unwrap());
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    assert!(
        view.read_with(cx, |v, _| v.wb.ws.exists(&moved)),
        "{status}"
    );
}

/// A folder opened by hand stays open when the tree is built again, as it is after
/// anything is made, moved or renamed.
#[gpui_kit::test]
fn folders_the_user_opened_stay_open_when_the_tree_is_rebuilt(cx: &mut TestAppContext) {
    let (ws, _) = workspace("kept-open", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    ws.create_request(&api, "health").unwrap();
    let (handle, view) = open(ws, cx);
    assert_eq!(rows(&view, cx), ["api", "users"], "folders start closed");
    click_row(row(&view, "api", cx), Modifiers::none(), handle, cx);
    assert_eq!(rows(&view, cx), ["api", "health", "users"]);
    click("new-collection", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| window.input("billing", cx))
        .unwrap();
    settle(handle, cx);
    click("name-submit", handle, cx);
    assert_eq!(rows(&view, cx), ["api", "health", "billing", "users"]);
    click_row(row(&view, "api", cx), Modifiers::none(), handle, cx);
    assert_eq!(
        rows(&view, cx),
        ["api", "billing", "users"],
        "and closes again"
    );
}

/// The filter finds requests inside closed folders, and Escape clears it, as in a search
/// field, putting the tree back as it was.
#[gpui_kit::test]
fn sidebar_filter_finds_requests_inside_closed_folders(cx: &mut TestAppContext) {
    let (ws, _) = workspace("filter-escape", "https://example.test/health");
    let users = ws.create_folder(&ws.collections(), "accounts").unwrap();
    ws.create_request(&users, "list accounts").unwrap();
    let (handle, view) = open(ws, cx);
    assert_eq!(rows(&view, cx), ["accounts", "users"]);
    let filter = view.read_with(cx, |v, _| v.filter.entity_id());
    type_into(filter, "LIST", handle, cx);
    assert_eq!(rows(&view, cx), ["accounts", "list accounts"]);
    press("escape", handle, cx);
    let (text, typed) = view.read_with(cx, |v, cx| {
        (
            v.wb.tree_filter.clone(),
            v.filter.read(cx).value().to_string(),
        )
    });
    assert_eq!((text.as_str(), typed.as_str()), ("", ""));
    assert_eq!(rows(&view, cx), ["accounts", "users"]);
}

/// The sidebar folds away, from its button or Cmd+\, and stays so for the next start.
#[gpui_kit::test]
fn the_sidebar_folds_away(cx: &mut TestAppContext) {
    let (ws, _) = workspace("fold", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    let shown = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.try_find("new-request").is_some()
        })
        .unwrap()
    };
    assert!(shown(cx));
    click("sidebar-toggle", handle, cx);
    assert!(!shown(cx), "the tree is gone");
    assert!(
        view.read_with(cx, |v, _| v.wb.ws.load_state().hide_sidebar),
        "and stays gone"
    );
    press("secondary-\\", handle, cx);
    assert!(shown(cx));
}

// fb20261116a: a first sync pulled 501 files one by one for ~4 minutes; each focus
// change meanwhile brought the tree and the database into step, pruned files the pull
// had just written, and the sync then pushed them as deletions. Until the pull is done,
// the tree is the sync's alone; after, coming back to the window reads it in.
#[gpui_kit::test]
fn regression_fb20261116a_focus_leaves_a_pulling_tree_alone(cx: &mut TestAppContext) {
    let (ws, _) = workspace("pulling", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    let id = apitool_core::store::new_id();
    let pulled = format!("collections/{id}.toml");
    std::fs::write(
        ws.root.join(&pulled),
        "name = \"pulled\"\nmethod = \"GET\"\nurl = \"http://x\"\n",
    )
    .unwrap();
    let in_db = |ws: &apitool_core::store::Workspace| {
        ws.tree_files().unwrap().iter().any(|(p, _)| *p == pulled)
    };
    let refocus = |cx: &mut TestAppContext| {
        gpui_kit::VisualTestContext::from_window(handle.into(), cx).deactivate_window();
        cx.update_window(handle.into(), |_, window, _| window.activate_window())
            .unwrap();
        settle(handle, cx);
    };
    view.update(cx, |v, _| v.wb.syncing = true);
    refocus(cx);
    assert!(
        !in_db(&ws),
        "the window read the tree in while a sync was writing it"
    );
    assert!(!rows(&view, cx).contains(&"pulled".to_owned()));
    view.update(cx, |v, _| v.wb.syncing = false);
    refocus(cx);
    assert!(
        in_db(&ws),
        "once the sync is done, focus reads the tree in again"
    );
    assert!(rows(&view, cx).contains(&"pulled".to_owned()));
}
