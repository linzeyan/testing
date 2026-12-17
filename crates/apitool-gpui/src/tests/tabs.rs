use std::path::PathBuf;

use gpui_kit::base::Root;
use gpui_kit::{Bounds, Entity, Pixels, ScrollDelta, TestAppContext, WindowHandle, point, px};

use super::*;
use crate::window::ApiWindow;

fn names(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<String> {
    view.read_with(cx, |v, _| {
        v.wb.tabs.iter().map(|t| v.wb.name_of(&t.path)).collect()
    })
}

fn open_path(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<PathBuf> {
    view.read_with(cx, |v, _| v.wb.open.as_ref().map(|o| o.path.clone()))
}

/// Opens each as a pinned tab, as a double click in the tree does.
fn pin_all(
    view: &Entity<ApiWindow>,
    paths: &[PathBuf],
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    for p in paths {
        cx.update_window(handle.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.wb.activate(p.clone(), true);
                v.sync(window, cx);
            })
        })
        .unwrap();
        settle(handle, cx);
    }
}

fn tab_bounds(ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) -> Bounds<Pixels> {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.within("tab-bar").find(ix).bounds()
    })
    .unwrap()
}

fn tab_menu(ix: usize, item: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").right_click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
    click_label(item, handle, cx);
}

/// Clicking a tab brings its request back, URL and all.
#[gpui_kit::test]
fn clicking_a_tab_switches_to_its_request(cx: &mut TestAppContext) {
    let (ws, users) = workspace("tab-switch", "https://example.test/users");
    let orders = ws.create_request(&ws.collections(), "orders").unwrap();
    let (handle, view) = open(ws, cx);
    pin_all(&view, &[users.clone(), orders.clone()], handle, cx);
    assert_eq!(open_path(&view, cx), Some(orders));
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").click(0usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(open_path(&view, cx), Some(users));
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "https://example.test/users");
}

/// A request opened with one click is a preview: the next one clicked takes its tab, so
/// browsing the tree doesn't pile up tabs. A double click keeps it.
#[gpui_kit::test]
fn a_preview_tab_is_reused_by_the_next_click(cx: &mut TestAppContext) {
    let (ws, users) = workspace("preview", "https://example.test/users");
    let orders = ws.create_request(&ws.collections(), "orders").unwrap();
    let (handle, view) = open(ws, cx);
    let click_row = |name: &str, twice: bool, cx: &mut TestAppContext| {
        let ix = row(&view, name, cx);
        cx.update_window(handle.into(), |_, window, cx| match twice {
            true => window.double_click(("row", ix), cx),
            false => window.click(("row", ix), cx),
        })
        .unwrap();
        settle(handle, cx);
    };
    let tabs = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| {
            (v.wb.tabs.iter())
                .map(|t| (t.path.clone(), t.preview))
                .collect::<Vec<_>>()
        })
    };
    click_row("users", false, cx);
    click_row("orders", false, cx);
    assert_eq!(tabs(cx), [(orders.clone(), true)]);
    click_row("orders", true, cx);
    assert_eq!(tabs(cx), [(orders.clone(), false)]);
    click_row("users", false, cx);
    assert_eq!(tabs(cx), [(orders, false), (users, true)]);
}

/// The tab menu closes others, those to the right or all, but never a tab with unsaved
/// edits: one question per tab would make Close All a chore. Closed tabs come back with
/// Cmd+Shift+T or the menu, newest first, each where it was; one deleted since is passed
/// over.
#[gpui_kit::test]
fn the_tab_menu_closes_in_bulk_but_never_drops_edits(cx: &mut TestAppContext) {
    let (ws, _) = workspace("tab-menu", "https://example.test/users");
    let dir = ws.collections();
    let paths: Vec<PathBuf> = (["a", "b", "c", "d"].into_iter())
        .map(|name| ws.create_request(&dir, name).unwrap())
        .collect();
    let (handle, view) = open(ws, cx);
    pin_all(&view, &paths, handle, cx);
    pin_all(&view, &paths[1..2], handle, cx);
    paste_url(&view, "http://edited", handle, cx);
    tab_menu(2, "Close tabs to the right", handle, cx);
    assert_eq!(names(&view, cx), ["a", "b", "c"]);
    tab_menu(2, "Close other tabs", handle, cx);
    assert_eq!(names(&view, cx), ["b", "c"]);
    let (dialog, status) = view.read_with(cx, |v, _| (v.wb.dialog.is_some(), v.wb.status.clone()));
    assert!(!dialog);
    assert_eq!(status, "1 tab with unsaved edits left open");
    tab_menu(1, "Duplicate request", handle, cx);
    assert!(
        names(&view, cx).contains(&"c copy".to_owned()),
        "{:?}",
        names(&view, cx)
    );
    tab_menu(0, "Close all tabs", handle, cx);
    assert_eq!(names(&view, cx), ["b"]);
    assert_eq!(draft(&view, cx).url, "http://edited");

    press("secondary-shift-t", handle, cx);
    assert_eq!(names(&view, cx), ["b", "c"]);
    tab_menu(0, "Reopen closed tab", handle, cx);
    assert_eq!(names(&view, cx), ["b", "c copy", "c"]);
    press("secondary-shift-t", handle, cx);
    assert_eq!(names(&view, cx), ["a", "b", "c copy", "c"]);
    assert_eq!(open_path(&view, cx).as_ref(), Some(&paths[0]));
    pin_all(&view, &paths[2..3], handle, cx);
    press("secondary-w", handle, cx);
    view.read_with(cx, |v, _| v.wb.ws.delete(&paths[2]).unwrap());
    press("secondary-shift-t", handle, cx);
    assert_eq!(names(&view, cx), ["a", "b", "c copy", "d"]);
}

/// The tab menu's Reveal opens the folders above the tab's request, clearing a filter
/// that hides it.
#[gpui_kit::test]
fn the_tab_menu_reveals_its_request_in_the_sidebar(cx: &mut TestAppContext) {
    let (ws, _) = workspace("reveal", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let health = ws.create_request(&api, "health").unwrap();
    let (handle, view) = open(ws, cx);
    pin_all(&view, &[health], handle, cx);
    assert_eq!(rows(&view, cx), ["api", "health", "users"]);
    let api_row = row(&view, "api", cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("row", api_row), cx)
    })
    .unwrap();
    settle(handle, cx);
    let filter = view.read_with(cx, |v, _| v.filter.entity_id());
    type_into(filter, "users", handle, cx);
    assert_eq!(rows(&view, cx), ["users"]);
    tab_menu(0, "Reveal in sidebar", handle, cx);
    assert_eq!(rows(&view, cx), ["api", "health", "users"]);
}

/// No scroll bar under the tabs, as in browsers: while they don't all fit, the wheel
/// moves the strip, the open tab is brought into view, and a list at the end reaches
/// every tab.
#[gpui_kit::test]
fn tabs_that_dont_fit_stay_in_reach_without_a_scroll_bar(cx: &mut TestAppContext) {
    let (ws, _) = workspace("tab-strip", "https://example.test/users");
    let dir = ws.collections();
    let paths: Vec<PathBuf> = (0..12)
        .map(|i| (ws.create_request(&dir, &format!("a request with a long name {i:02}"))).unwrap())
        .collect();
    let (handle, view) = open(ws, cx);
    let listed = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.within("tab-bar").try_find("more").is_some()
        })
        .unwrap()
    };
    pin_all(&view, &paths[..1], handle, cx);
    assert!(!listed(cx), "nothing to list yet");
    pin_all(&view, &paths[1..], handle, cx);
    settle(handle, cx);
    let strip = view.read_with(cx, |v, _| v.tab_scroll.bounds());
    let shown = |ix: usize, cx: &mut TestAppContext| {
        let tab = tab_bounds(ix, handle, cx);
        tab.left() >= strip.left() - px(1.) && tab.right() <= strip.right() + px(1.)
    };
    assert!(listed(cx));
    assert!(shown(11, cx), "the last opened");
    assert!(!shown(0, cx), "the first is scrolled out");

    cx.update_window(handle.into(), |_, window, cx| {
        window
            .within("tab-bar")
            .scroll(11usize, ScrollDelta::Lines(point(0., 500.)), cx);
    })
    .unwrap();
    settle(handle, cx);
    assert!(shown(0, cx), "wheeled to the start");
    assert!(!shown(11, cx));

    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").click("more", cx)
    })
    .unwrap();
    settle(handle, cx);
    click_label("a request with a long name 05", handle, cx);
    assert_eq!(open_path(&view, cx).as_ref(), Some(&paths[5]));
    assert!(shown(5, cx), "picked from the list");
}
