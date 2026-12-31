use apitool_core::appearance::Theme as Look;
use apitool_core::i18n::Lang;
use apitool_core::model::KeyValue;
use apitool_core::store::{SYNC_PASSPHRASE, SYNC_TOKEN};
use apitool_core::sync::Outcome;
use apitool_core::update::{CURRENT, Release};
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::tabs::Update;
use apitool_core::workbench::tasks::Msg;
use gpui_kit::base::Root;
use gpui_kit::component::{ActiveTheme as _, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px};

use super::{click, click_id, hide_title_bar, open, press, settle, show, type_into, workspace};
use crate::settings::Field;
use crate::window::ApiWindow;

fn field(view: &Entity<ApiWindow>, field: Field, cx: &mut TestAppContext) -> gpui_kit::EntityId {
    view.read_with(cx, |v, _| v.settings_ui.input(field).unwrap().entity_id())
}

fn tab(ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    click_id(("settings-tab", ix), handle, cx);
}

/// What the background hands the window, as its repaint would.
fn receive(
    view: &Entity<ApiWindow>,
    msg: Msg,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    view.read_with(cx, |v, _| v.wb.tx.send(msg).unwrap());
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.wb.receive(&v.repaint.clone());
            v.sync(window, cx);
        })
    })
    .unwrap();
    settle(handle, cx);
}

/// Cmd+, opens Settings over the window; its look changes the window at once, and is
/// kept for the next start once Settings closes, with Escape as any dialog.
#[gpui_kit::test]
fn settings_change_the_look_at_once_and_keep_it(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-look", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    press("secondary-,", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.settings));
    click_id(("theme", 2usize), handle, cx);
    let mode = cx.update(|cx| cx.theme().mode);
    assert_eq!(mode, ThemeMode::Dark, "the window, not only the setting");
    click_id(("language", 1usize), handle, cx);
    assert_eq!(
        apitool_core::i18n::t("Settings"),
        "設定",
        "the text at once"
    );
    press("escape", handle, cx);
    let (open, state) = view.read_with(cx, |v, _| (v.wb.settings, v.wb.ws.load_state()));
    assert!(!open);
    assert_eq!(state.appearance.theme, Look::Dark);
    assert_eq!(state.appearance.language, Lang::ZhTw);
    apitool_core::i18n::set(Lang::English);
}

/// Network fields edit a copy: a proxy half typed is never used. Apply puts them in
/// force; Close without it drops them and says so.
#[gpui_kit::test]
fn network_settings_take_effect_only_on_apply(cx: &mut TestAppContext) {
    // Apply builds the client on the workbench's tokio thread, as in the app.
    cx.executor().allow_parking();
    let (ws, _) = workspace("settings-network", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    press("secondary-,", handle, cx);
    tab(1, handle, cx);
    let timeout = field(&view, Field::Timeout, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", timeout), cx);
        window.press("secondary-a", cx);
        window.input("5", cx);
    })
    .unwrap();
    settle(handle, cx);
    let now = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.network.timeout_secs);
    assert_eq!(now(cx), 60, "not before Apply");
    click("settings-apply", handle, cx);
    assert_eq!(now(cx), 5);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.ws.load_state().network.timeout_secs),
        5
    );

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", timeout), cx);
        window.press("secondary-a", cx);
        window.input("9", cx);
    })
    .unwrap();
    settle(handle, cx);
    click("settings-close", handle, cx);
    let (secs, status) =
        view.read_with(cx, |v, _| (v.wb.network.timeout_secs, v.wb.status.clone()));
    assert_eq!(secs, 5, "dropped");
    assert_eq!(status, "Network settings not applied: closed without Apply");
}

/// A CA file on a share that came with the workspace's database is used once its user
/// picks it, the same file too: nothing is left to Apply then.
#[gpui_kit::test]
fn regression_fb20261231h_a_ca_file_on_a_share_is_used_once_picked(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, path) = workspace("settings-share", "http://127.0.0.1:1/");
    let file = r"\\gpui-ca.test\share\ca.pem";
    let mut state = ws.load_state();
    state.network.ca_file = file.into();
    ws.save_state(&state);
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let sent = |cx: &mut TestAppContext| {
        view.update(cx, |v, _| v.wb.response = None);
        settle(handle, cx);
        click("send", handle, cx);
        let done = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.response.is_some());
        for _ in 0..1500 {
            settle(handle, cx);
            if done(cx) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let error = |v: &ApiWindow| {
            v.wb.response
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .err()
                .cloned()
        };
        view.read_with(cx, |v, _| error(v)).unwrap()
    };
    let e = sent(cx);
    assert!(e.contains("only used once it's picked"), "{e}");
    press("secondary-,", handle, cx);
    tab(1, handle, cx);
    click_id(("ca-browse", 0usize), handle, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file.into()]));
    settle(handle, cx);
    click("settings-close", handle, cx);
    let e = sent(cx);
    assert!(
        e.contains("gpui-ca.test") && !e.contains("only used once"),
        "{e}"
    );
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_uploads());
    assert!(kept.contains("gpui-ca.test"), "{kept}");
}

/// A timeout out of range is said to be wrong, with what to type, and isn't applied:
/// it used to be clamped to the nearest one without a word.
#[gpui_kit::test]
fn a_timeout_out_of_range_is_called_out(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-range", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    press("secondary-,", handle, cx);
    tab(1, handle, cx);
    let timeout = field(&view, Field::Timeout, cx);
    let error =
        |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.settings_ui.error(Field::Timeout));
    let wrong = apitool_core::i18n::tf("Enter a whole number from {} to {}", &[&1, &3600]);
    let retype = |text: &str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("input", timeout), cx);
            window.press("secondary-a", cx);
            window.input(text, cx);
        })
        .unwrap();
        settle(handle, cx);
    };
    assert_eq!(error(cx), None);
    retype("99999", cx);
    assert_eq!(error(cx), Some(wrong));
    let edited = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| {
            v.wb.network_editor.as_ref().unwrap().timeout_secs
        })
    };
    assert_eq!(edited(cx), 60);
    retype("90", cx);
    assert_eq!(error(cx), None);
    assert_eq!(edited(cx), 90);
}

/// The token and the passphrase go to the workspace's sealed store, never into the
/// window's saved state; Sync now waits for what's missing; a conflict asks first.
#[gpui_kit::test]
fn sync_keeps_its_token_apart_and_asks_about_conflicts(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-sync", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-,", handle, cx);
    tab(4, handle, cx);
    let blocked = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.sync_blocked());
    assert_eq!(blocked(cx), Some("Fill in the repository and branch first"));
    click("sync-now", handle, cx);
    assert!(
        !view.read_with(cx, |v, _| v.wb.syncing),
        "greyed: nothing starts"
    );

    type_into(
        field(&view, Field::Repo, cx),
        "https://github.com/o/r",
        handle,
        cx,
    );
    assert_eq!(blocked(cx), Some("Paste a token first"));
    type_into(field(&view, Field::Token, cx), "ghp_s3cret", handle, cx);
    assert_eq!(blocked(cx), None);
    click("share-cookies", handle, cx);
    assert_eq!(
        blocked(cx),
        Some("Set a passphrase first: what's ticked goes encrypted")
    );
    type_into(
        field(&view, Field::Passphrase, cx),
        "pa55phrase",
        handle,
        cx,
    );
    assert_eq!(blocked(cx), None);
    click("settings-close", handle, cx);
    assert_eq!(ws.sync_secret(SYNC_TOKEN), Ok(Some("ghp_s3cret".into())));
    assert_eq!(
        ws.sync_secret(SYNC_PASSPHRASE),
        Ok(Some("pa55phrase".into()))
    );
    let state = ws.load_state();
    assert_eq!(state.remote.path(), "o/r");
    assert!(state.remote.share.cookies && !state.remote.share.secrets);
    let sealed = cfg!(any(windows, target_os = "macos"));
    for file in ["apitool.db", "apitool.db-wal"]
        .into_iter()
        .filter(|_| sealed)
    {
        let bytes = std::fs::read(ws.root.join(file)).unwrap_or_default();
        let plain = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
        assert!(!plain("s3cret") && !plain("pa55"), "in {file} as typed");
    }
    press("secondary-,", handle, cx);
    let empty = view.read_with(cx, |v, cx| {
        let token = v.settings_ui.input(Field::Token).unwrap();
        token.read(cx).value().is_empty()
    });
    assert!(empty, "reopened, the field lets go of it too");
    press("escape", handle, cx);

    let both = vec![
        "collections/users/list.toml".into(),
        "environments/dev.toml".into(),
    ];
    receive(&view, Msg::Synced(Ok(Outcome::Conflicts(both))), handle, cx);
    let asked = view.read_with(cx, |v, _| {
        matches!(v.wb.dialog, Some(Dialog::RemoteConflict(_)))
    });
    assert!(asked);
    click("conflict-cancel", handle, cx);
    let (dialog, syncing) = view.read_with(cx, |v, _| (v.wb.dialog.is_some(), v.wb.syncing));
    assert!(!dialog && !syncing);
}

/// How often the window syncs by itself is picked in Settings and kept.
#[gpui_kit::test]
fn the_workspace_syncs_by_itself_as_often_as_settings_say(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-every", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-,", handle, cx);
    tab(4, handle, cx);
    click("remote-every", handle, cx);
    // Off, every 5, 15, 30 minutes, every hour.
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(2usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.remote.every), 15);
    click("settings-close", handle, cx);
    assert_eq!(ws.load_state().remote.every, 15);
}

/// MCP's host and port are where the window listens; a change moves it once the field
/// is let go (Enter), not per keystroke; the token is copied with a click.
#[gpui_kit::test]
fn the_window_serves_mcp_where_settings_say(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, _) = workspace("settings-mcp", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-,", handle, cx);
    tab(3, handle, cx);
    click("mcp-window", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.mcp_window));
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let input = field(&view, Field::McpPort, cx);
    type_into(input, &port.to_string(), handle, cx);
    let (bound, rebind) = view.read_with(cx, |v, _| (v.wb.mcp_bind_port, v.wb.mcp_rebind));
    assert_eq!(bound, port);
    assert!(!rebind, "not while typing");
    settle(handle, cx);
    let at = format!("127.0.0.1:{port}");
    assert_ne!(ws.load_state().mcp_addr, at, "not while typing");
    press("enter", handle, cx);
    settle(handle, cx);
    let state = ws.load_state();
    assert_eq!(state.mcp_addr, at);
    click("copy-token", handle, cx);
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied, Some(state.mcp_token));
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.status.clone()),
        "Copied the token"
    );
    view.update(cx, |v, _| v.wb.stop_mcp());
}

/// A newer release is offered under Updates, with its notes; the same one is no news.
#[gpui_kit::test]
fn a_newer_release_shows_in_settings(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-update", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    let release = |version: &str| Release {
        version: version.into(),
        page: "https://example.test/notes".into(),
        archive: None,
    };
    receive(&view, Msg::Latest(Ok(release("999.0.0"))), handle, cx);
    press("secondary-,", handle, cx);
    tab(2, handle, cx);
    let shown = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
            .unwrap()
    };
    assert!(shown("release-notes", cx));
    assert!(!shown("install-update", cx), "no build for this platform");
    receive(&view, Msg::Latest(Ok(release(CURRENT))), handle, cx);
    assert!(!shown("release-notes", cx));
}

/// The only place the app asks for support: a link the user looks for, never a prompt.
#[gpui_kit::test]
fn the_sponsor_link_opens_the_support_page(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-sponsor", "https://example.test/users");
    let (handle, _) = open(ws, cx);
    press("secondary-,", handle, cx);
    let at = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| window.find(id).bounds())
            .unwrap()
    };
    let mut places = Vec::new();
    for i in 0..5 {
        tab(i, handle, cx);
        let (link, close) = (at("sponsor", cx), at("settings-close", cx));
        assert!((link.center().y - close.center().y).abs() < px(2.));
        assert!(link.left() > close.right(), "tab {i}: {link:?} {close:?}");
        places.push(link);
    }
    assert!(places.iter().all(|p| *p == places[0]), "{places:?}");
    assert_eq!(cx.opened_url(), None);
    click("sponsor", handle, cx);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://linzeyan.github.io/support/")
    );
}

/// The system's title bar is a choice only where it can be hidden; without it the window
/// has its own.
#[gpui_kit::test]
fn settings_show_the_systems_title_bar(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-title-bar", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-,", handle, cx);
    let shown = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
            .unwrap()
    };
    assert!(!shown("system-title-bar", cx), "a Mac's is merged already");
    hide_title_bar(&view, handle, cx);
    assert!(!shown("title-bar-restart", cx));
    click("system-title-bar", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.appearance.system_title_bar));
    assert_eq!(shown("title-bar-restart", cx), cfg!(windows));
    press("escape", handle, cx);
    assert!(ws.load_state().appearance.system_title_bar);
}

/// Restart now is in Settings, and what was changed there was kept only by closing it: the
/// new apitool started without any of it, the title bar it was restarted for included.
#[gpui_kit::test]
fn regression_fb20261230d_restart_now_keeps_what_settings_changed(cx: &mut TestAppContext) {
    let (ws, _) = workspace("settings-restart", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    hide_title_bar(&view, handle, cx);
    press("secondary-,", handle, cx);
    click("system-title-bar", handle, cx);
    view.update(cx, |v, cx| {
        v.wb.update = Update::Installed("9.0.0".into());
        cx.notify();
    });
    tab(2, handle, cx);
    assert!(!ws.load_state().appearance.system_title_bar);
    click("restart-now", handle, cx);
    assert!(ws.load_state().appearance.system_title_bar);
    assert!(ws.load_window().is_some(), "and where the window was");
}

/// A console program on Windows has a console window opened behind its own, and the
/// taskbar shows the console's icon for it.
#[test]
fn regression_fb20261230c_windows_opens_no_console() {
    let attribute = r#"#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]"#;
    assert!(include_str!("../main.rs").starts_with(attribute));
}

/// Each part Duplicate takes along can be left out, and is from then on.
#[gpui_kit::test]
fn settings_say_what_duplicate_copies(cx: &mut TestAppContext) {
    let (ws, path) = workspace("settings-copied", "https://example.test/users");
    let mut req = ws.load_request(&path).unwrap();
    req.headers = vec![KeyValue::new("X-Mine", "1")];
    req.description = "kept".into();
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws.clone(), cx);
    show(&view, path.clone(), handle, cx);
    press("secondary-,", handle, cx);
    let parts = view.read_with(cx, |v, _| v.wb.copied.clone().switches().map(|(_, on)| *on));
    assert_eq!(
        parts, [true; 10],
        "everything, as before there was a choice"
    );
    click_id(("copied", 0usize), handle, cx);
    press("escape", handle, cx);
    press("secondary-d", handle, cx);
    let copy = view.read_with(cx, |v, _| v.wb.open.as_ref().unwrap().draft.clone());
    assert!(copy.headers.is_empty(), "{:?}", copy.headers);
    assert_eq!(copy.description, "kept");
    assert!(!ws.load_state().copied.headers);
}
