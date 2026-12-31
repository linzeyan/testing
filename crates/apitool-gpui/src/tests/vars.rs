use std::time::Duration;

use apitool_core::model::{Auth, Body, KeyValue};
use apitool_core::store::Workspace;
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::palette::RED;
use apitool_core::workbench::tabs::{FolderTab, ReqTab, ScriptTab};
use gpui_kit::base::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, Context, ElementId, Entity, EntityId, Pixels, TestAppContext, Window,
    WindowHandle, point, px,
};

use super::{
    click, click_id, click_label, draft, open, paste_url, press, settle, show, type_into, workspace,
};
use crate::varfield::PAINTED;
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

/// The request `users` open, with `dev` active and its `host` going nowhere.
fn with_request(name: &str, cx: &mut TestAppContext) -> (Handle, Entity<ApiWindow>, Workspace) {
    let (ws, path) = workspace(name, "");
    ws.save_env(Some("dev"), &[KeyValue::new("host", "127.0.0.1:1")], &[])
        .unwrap();
    let (handle, view) = open(ws.clone(), cx);
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("dev".into()))
    });
    show(&view, path, handle, cx);
    (handle, view, ws)
}

/// Does `f` to the window as something outside it would, then lets it draw.
fn act(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>),
) {
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            f(v, window, cx);
            v.sync(window, cx);
            cx.notify();
        })
    })
    .unwrap();
    settle(handle, cx);
}

fn input(text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.input(text, cx))
        .unwrap();
    settle(handle, cx);
}

/// How many elements read out as `label`.
fn labels(label: &str, handle: Handle, cx: &mut TestAppContext) -> usize {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find_all_by_label(label).len()
    })
    .unwrap()
}

fn exists(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

fn bounds(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> Bounds<Pixels> {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.find(id).bounds())
        .unwrap()
}

fn right_click(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, cx| window.right_click(id, cx))
        .unwrap();
    settle(handle, cx);
}

fn url(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    view.read_with(cx, |v, cx| v.url.read(cx).value().to_string())
}

fn url_id(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> EntityId {
    view.read_with(cx, |v, _| v.url.entity_id())
}

/// The Variables panel's field holding `value`.
fn quick_field(view: &Entity<ApiWindow>, value: &str, cx: &mut TestAppContext) -> Option<EntityId> {
    view.read_with(cx, |v, cx| {
        (v.env_ui.quick.iter())
            .find(|(.., i)| i.read(cx).value() == value)
            .map(|(.., i)| i.entity_id())
    })
}

fn quick_masked(view: &Entity<ApiWindow>, name: &str, cx: &mut TestAppContext) -> bool {
    view.read_with(cx, |v, cx| {
        let (.., input) = (v.env_ui.quick.iter())
            .find(|(_, n, ..)| n == name)
            .unwrap();
        input.read(cx).presentation().is_masked()
    })
}

/// Waits for the send under way to be answered.
fn answered(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) -> String {
    for _ in 0..300 {
        settle(handle, cx);
        let text = view.read_with(cx, |v, _| {
            let shown = v.wb.response.as_ref().filter(|_| v.wb.pending.is_empty())?;
            Some(
                shown
                    .result
                    .as_ref()
                    .map_or_else(|e| e.clone(), |r| r.text.clone()),
            )
        });
        if let Some(text) = text {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no answer");
}

fn until(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    done: impl Fn(&ApiWindow) -> bool,
) {
    for _ in 0..300 {
        settle(handle, cx);
        if view.read_with(cx, |v, _| done(v)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out");
}

fn painted(field: EntityId) -> Vec<(String, bool)> {
    PAINTED.with(|p| p.borrow().get(&field).cloned().unwrap_or_default())
}

fn press_n(key: &str, n: usize, handle: Handle, cx: &mut TestAppContext) {
    for _ in 0..n {
        cx.update_window(handle.into(), |_, window, cx| window.press(key, cx))
            .unwrap();
    }
    settle(handle, cx);
}

/// Secret values stay hidden in the Variables panel and the environment editor until the
/// eye shows them: the screen may be shared. Shared values show as they are.
#[gpui_kit::test]
fn secret_values_are_masked_until_the_eye_shows_them(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-masked", "");
    let (shared, secret) = (
        KeyValue::new("host", "api.local"),
        KeyValue::new("token", "s3cr3t"),
    );
    ws.save_env(Some("prod"), &[shared], &[secret]).unwrap();
    let (handle, view) = open(ws, cx);
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("prod".into()));
        v.wb.quick_look = true;
    });
    assert!(!quick_masked(&view, "host", cx) && quick_masked(&view, "token", cx));
    click("ql-secrets-eye", handle, cx);
    assert!(
        !quick_masked(&view, "token", cx),
        "the panel's eye shows it"
    );
    click("ql-secrets-eye", handle, cx);
    assert!(quick_masked(&view, "token", cx));
    act(&view, handle, cx, |v, w, cx| {
        v.edit_env(Some("prod".into()), &[], w, cx)
    });
    let masked = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| v.env_ui.secret.read(cx).masked(0, cx))
    };
    assert!(masked(cx), "the editor");
    click("env-secrets-eye", handle, cx);
    assert!(!masked(cx));
}

/// A secret is masked until the eye shows it. A {{reference}} isn't the secret, only
/// where it lives: it shows, with no eye, and typing the `{{` that turns a masked field
/// into one keeps the focus, so the rest of the name lands there too.
#[gpui_kit::test]
fn a_secret_is_masked_until_shown_and_a_reference_never_is(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("secret", cx);
    act(&view, handle, cx, |v, _, _| {
        v.wb.req_tab = ReqTab::Auth;
        v.wb.open.as_mut().unwrap().draft.auth = Auth::Basic {
            username: "ada".into(),
            password: String::new(),
        };
    });
    let field = view.read_with(cx, |v, cx| v.auth.read(cx).field("password").unwrap());
    let password = |cx: &mut TestAppContext| match draft(&view, cx).auth {
        Auth::Basic { password, .. } => password,
        _ => unreachable!(),
    };
    let masked = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let v = view.read(cx);
            let state = v.auth.read(cx).field_state("password").unwrap();
            state.read(cx).presentation().is_masked()
        })
    };
    type_into(field, "hunter2", handle, cx);
    assert_eq!(password(cx), "hunter2");
    assert!(masked(cx));
    let eye = |handle: Handle, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.within(("input", field)).click("toggle-mask", cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    eye(handle, cx);
    assert!(!masked(cx), "shown");
    eye(handle, cx);
    assert!(masked(cx));

    act(&view, handle, cx, |v, _, _| {
        if let Auth::Basic { password, .. } = &mut v.wb.open.as_mut().unwrap().draft.auth {
            password.clear();
        }
    });
    type_into(field, "{{", handle, cx);
    input("pw}}", handle, cx);
    assert_eq!(password(cx), "{{pw}}");
    assert!(!masked(cx));
    let has_eye = cx
        .update_window(handle.into(), |_, window, _| {
            window
                .within(("input", field))
                .try_find("toggle-mask")
                .is_some()
        })
        .unwrap();
    assert!(!has_eye, "no eye for a reference");
}

/// Any environment is edited from the list without switching to it; New environment is
/// only in the list, not a + beside Globals that read as "add a global".
#[gpui_kit::test]
fn an_environment_is_edited_from_the_list_without_switching(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-list", "");
    for name in ["dev", "prod"] {
        ws.save_env(Some(name), &[], &[]).unwrap();
    }
    let (handle, view) = open(ws, cx);
    assert!(!exists("env-new", handle, cx), "only in the list");
    click("env-picker", handle, cx);
    assert!(exists("env-new", handle, cx));
    click_label("Edit prod", handle, cx);
    let (editing, active) = view.read_with(cx, |v, _| {
        (
            v.wb.env_editor.as_ref().map(|e| e.env.clone()),
            v.wb.active_env.clone(),
        )
    });
    assert_eq!(editing, Some(Some("prod".into())));
    assert_eq!(active, None);
}

/// A new environment from the list, its variable typed and saved from the keyboard, and
/// a request using it goes out with it filled in.
#[gpui_kit::test]
fn new_environment_variable_resolves_in_the_url(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, path) = workspace("env-new", "");
    let (handle, view) = open(ws, cx);
    click("env-picker", handle, cx);
    click("env-new", handle, cx);
    input("dev", handle, cx);
    press("enter", handle, cx);
    let (dialog, editing) = view.read_with(cx, |v, _| {
        (v.wb.dialog.is_some(), v.wb.env_editor.is_some())
    });
    assert!(!dialog);
    assert!(
        editing,
        "the same Enter must not also save and close the new editor"
    );
    input("host", handle, cx);
    let addr = apitool_core::http::tests::echo_server();
    let host = addr.trim_end_matches("/users").to_owned();
    let value = view.read_with(cx, |v, cx| v.env_ui.shared.read(cx).field(Some(0), 1));
    type_into(value, &host, handle, cx);
    press("enter", handle, cx);
    let (editing, saved) = view.read_with(cx, |v, _| {
        (v.wb.env_editor.is_some(), v.wb.vars.get("host").cloned())
    });
    assert!(!editing);
    assert_eq!(saved, Some(host.clone()));

    show(&view, path, handle, cx);
    paste_url(&view, "{{host}}/x", handle, cx);
    assert!(!exists("undefined", handle, cx));
    click("send", handle, cx);
    let text = answered(&view, handle, cx);
    assert!(text.to_lowercase().starts_with("get /x http/1.1"), "{text}");
    let sent = view.read_with(cx, |v, _| {
        let shown = v.wb.response.as_ref().unwrap();
        shown.result.as_ref().unwrap().head.timeline()
    });
    assert!(sent.contains(&format!("> GET http://{host}/x\n")), "{sent}");
}

/// The editor of a new environment opens with its key field focused; Cmd+S saves the
/// environment, not the request behind it; Close never silently throws typed variables
/// away.
#[gpui_kit::test]
fn new_environment_opens_ready_to_type_and_never_drops_variables(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-keys", "");
    let (handle, view) = open(ws, cx);
    click("env-picker", handle, cx);
    click("env-new", handle, cx);
    input("dev", handle, cx);
    click("name-submit", handle, cx);
    input("host", handle, cx);
    press("tab", handle, cx);
    input("abc", handle, cx);
    press("secondary-s", handle, cx);
    let (editing, host) = view.read_with(cx, |v, _| {
        (v.wb.env_editor.is_some(), v.wb.vars.get("host").cloned())
    });
    assert!(!editing);
    assert_eq!(host.as_deref(), Some("abc"));

    click("env-edit-active", handle, cx);
    input("tmp", handle, cx);
    click("env-close", handle, cx);
    let asked = view.read_with(cx, |v, _| {
        v.wb.env_editor.as_ref().map(|e| e.confirm_discard)
    });
    assert_eq!(asked, Some(true), "first Close only warns");
    assert_eq!(labels("Discard changes", handle, cx), 1);
    click("env-close", handle, cx);
    let (editing, tmp) = view.read_with(cx, |v, _| {
        (v.wb.env_editor.is_some(), v.wb.vars.contains_key("tmp"))
    });
    assert!(!editing && !tmp);
}

/// Deleting an environment asks first; Escape is the question's, the editor under it stays.
#[gpui_kit::test]
fn deleting_an_environment_asks_first(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-delete", "");
    ws.save_env(Some("dev"), &[KeyValue::new("host", "h")], &[])
        .unwrap();
    let (handle, view) = open(ws, cx);
    act(&view, handle, cx, |v, w, cx| {
        v.wb.set_env(Some("dev".into()));
        v.edit_env(Some("dev".into()), &[], w, cx);
    });
    click("env-delete", handle, cx);
    let asked = "Delete the environment \"dev\", its secret values too? This can't be undone.";
    assert_eq!(labels(asked, handle, cx), 1);
    press("escape", handle, cx);
    let state = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| {
            let dev = v.wb.envs.contains(&"dev".to_owned());
            (v.wb.dialog.is_some(), v.wb.env_editor.is_some(), dev)
        })
    };
    assert_eq!(state(cx), (false, true, true));
    click("env-delete", handle, cx);
    assert_eq!(labels("Delete dev", handle, cx), 1);
    click("confirm-go", handle, cx);
    assert_eq!(state(cx), (false, false, false));
    let active = view.read_with(cx, |v, _| v.wb.active_env.clone());
    assert_eq!(active, None, "no longer active");
}

/// Copy as Postman environment copies what the editor shows, unsaved rows included, and
/// leaves the editor open.
#[gpui_kit::test]
fn an_environment_copies_for_postman_as_the_editor_shows_it(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-postman", "");
    let (host, token) = (KeyValue::new("host", "h"), KeyValue::new("token", "s"));
    ws.save_env(
        Some("dev"),
        std::slice::from_ref(&host),
        std::slice::from_ref(&token),
    )
    .unwrap();
    let (handle, view) = open(ws, cx);
    act(&view, handle, cx, |v, w, cx| {
        v.edit_env(Some("dev".into()), &[], w, cx)
    });
    input("port", handle, cx);
    let value = view.read_with(cx, |v, cx| v.env_ui.shared.read(cx).field(Some(1), 1));
    type_into(value, "8443", handle, cx);
    click("env-postman", handle, cx);
    let copied = cx
        .read_from_clipboard()
        .and_then(|c| c.text())
        .expect("nothing copied");
    let Ok(apitool_core::postman::Import::Environment {
        name,
        shared,
        secret,
    }) = apitool_core::import::parse(&copied)
    else {
        panic!("not a Postman environment: {copied}");
    };
    let port = KeyValue::new("port", "8443");
    assert_eq!(
        (name.as_str(), shared, secret),
        ("dev", vec![host, port], vec![token])
    );
    let (status, editing) =
        view.read_with(cx, |v, _| (v.wb.status.clone(), v.wb.env_editor.is_some()));
    assert_eq!(status, "Copied dev as a Postman environment");
    assert!(editing, "copying doesn't close the editor");
}

/// The environment editor sits over a request: typing into its script goes into the
/// environment's, not the request's behind it, and Escape leaves the field before it
/// closes the editor.
#[gpui_kit::test]
fn the_environment_editor_keeps_its_fields_and_escape_to_itself(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("env-over-request", cx);
    act(&view, handle, cx, |v, w, cx| {
        (v.wb.req_tab, v.wb.script_tab) = (ReqTab::Scripts, ScriptTab::Pre);
        v.edit_env(Some("dev".into()), &[], w, cx);
    });
    click_id(("env-tab", 4usize), handle, cx);
    let tab = view.read_with(cx, |v, _| v.wb.env_editor.as_ref().unwrap().tab);
    assert!(tab == FolderTab::Scripts);
    let pre = view.read_with(cx, |v, cx| v.env_ui.scripts.read(cx).pre.entity_id());
    type_into(pre, "x", handle, cx);
    press("enter", handle, cx);
    let (env, request) = view.read_with(cx, |v, _| {
        let ed = v.wb.env_editor.as_ref().unwrap();
        (
            ed.scope.pre_request.clone(),
            v.wb.open.as_ref().unwrap().draft.pre_request.clone(),
        )
    });
    assert_eq!(env, "x\n");
    assert_eq!(request, "", "the request's untouched");
    press("escape", handle, cx);
    let asked = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| {
            v.wb.env_editor.as_ref().map(|e| e.confirm_discard)
        })
    };
    assert_eq!(asked(cx), Some(false), "Escape left the script only");
    press("escape", handle, cx);
    assert_eq!(asked(cx), Some(true), "then asks before dropping the edit");
}

/// With the sidebar hidden, the environment shows and switches at the end of the tab
/// strip: it was out of sight and out of reach.
#[gpui_kit::test]
fn the_environment_stays_in_reach_with_the_sidebar_hidden(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("env-hidden", cx);
    click("sidebar-toggle", handle, cx);
    assert!(!exists("sidebar", handle, cx));
    let picker = bounds("env-picker", handle, cx);
    assert!(
        picker.bottom() <= bounds("method", handle, cx).top(),
        "in the tab strip"
    );
    click("env-picker", handle, cx);
    click("env-none", handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.active_env.clone()), None);
}

/// The sidebar folds away and stays so; the active environment can be painted, prod red
/// across the top, kept for the next start, and only it.
#[gpui_kit::test]
fn the_sidebar_folds_away_and_prod_can_be_painted_red(cx: &mut TestAppContext) {
    let (ws, _) = workspace("env-color", "");
    ws.save_env(Some("prod"), &[], &[]).unwrap();
    let (handle, view) = open(ws.clone(), cx);
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("prod".into()))
    });
    click("sidebar-toggle", handle, cx);
    assert!(!exists("new-request", handle, cx), "the tree is gone");
    assert!(ws.load_state().hide_sidebar, "and stays gone");
    click("sidebar-toggle", handle, cx);
    click("env-colour", handle, cx);
    click_label("● Red", handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.env_rgb()), Some(RED));
    assert_eq!(ws.load_state().env_colors.get("prod"), Some(&RED));
    assert!(exists("env-strip", handle, cx));
    act(&view, handle, cx, |v, _, _| v.wb.set_env(None));
    assert_eq!(view.read_with(cx, |v, _| v.wb.env_rgb()), None);
    assert!(
        !exists("env-strip", handle, cx),
        "other environments aren't painted"
    );
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("prod".into()))
    });
    click("env-colour", handle, cx);
    click_label("None", handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.env_rgb()), None);
}

/// A global typed into the Globals editor is saved to the workspace and listed, with the
/// environment's variables, in the Variables panel.
#[gpui_kit::test]
fn globals_persist_and_appear_in_quick_look(cx: &mut TestAppContext) {
    let (handle, view, ws) = with_request("globals", cx);
    click("env-globals", handle, cx);
    input("apiKey", handle, cx);
    let value = view.read_with(cx, |v, cx| v.env_ui.shared.read(cx).field(Some(0), 1));
    type_into(value, "k-123", handle, cx);
    click("env-save", handle, cx);
    let saved = view.read_with(cx, |v, _| v.wb.globals.get("apiKey").cloned());
    assert_eq!(saved.as_deref(), Some("k-123"));
    let reopened = Workspace::open(ws.root.clone()).unwrap();
    assert_eq!(reopened.env_vars(None).unwrap()["apiKey"], "k-123");
    click("quick-look", handle, cx);
    assert!(quick_field(&view, "k-123", cx).is_some());
    assert!(
        quick_field(&view, "127.0.0.1:1", cx).is_some(),
        "env vars listed too"
    );
}

/// A value edited in the Variables panel is saved where it lives: an environment's shared
/// value stays shared (it's what reaches git), a global shadowed by it is still listed,
/// and Esc leaves a value as it was.
#[gpui_kit::test]
fn a_variable_is_edited_where_it_lives_in_the_variables_panel(cx: &mut TestAppContext) {
    let (handle, view, ws) = with_request("vars-panel", cx);
    ws.set_var(None, "host", "global-host", false).unwrap();
    act(&view, handle, cx, |v, _, _| v.wb.reload_vars());
    click("quick-look", handle, cx);
    let field = quick_field(&view, "127.0.0.1:1", cx).unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", field), cx);
        window.press("secondary-a", cx);
        window.input("10.0.0.2:80", cx);
    })
    .unwrap();
    settle(handle, cx);
    press("enter", handle, cx);
    let host = view.read_with(cx, |v, _| v.wb.vars["host"].clone());
    assert_eq!(host, "10.0.0.2:80");
    let (shared, secret) = ws.load_env(Some("dev")).unwrap();
    let has = |kv: &[KeyValue]| kv.iter().any(|v| v.key == "host");
    assert!(has(&shared) && !has(&secret), "{shared:?} {secret:?}");
    assert_eq!(
        labels("host", handle, cx),
        2,
        "the global stays listed under the environment's"
    );
    let global = quick_field(&view, "global-host", cx).unwrap();
    type_into(global, "-typo", handle, cx);
    press("escape", handle, cx);
    let kept = view.read_with(cx, |v, _| v.wb.globals["host"].clone());
    assert_eq!(kept, "global-host");
    assert!(
        quick_field(&view, "global-host", cx).is_some(),
        "shown as it was"
    );
}

/// `{{ho` and Enter pick `host`, the cursor after its braces; the Enter doesn't also send.
#[gpui_kit::test]
fn typing_double_braces_autocompletes_a_variable(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("complete", cx);
    let field = url_id(&view, cx);
    type_into(field, "{{ho", handle, cx);
    assert!(labels("host", handle, cx) > 0, "offered");
    press("enter", handle, cx);
    assert_eq!(draft(&view, cx).url, "{{host}}");
    let pending = view.read_with(cx, |v, _| v.wb.pending.len());
    assert_eq!(
        pending, 0,
        "Enter picked the suggestion; it must not also send"
    );
    input("/x", handle, cx);
    assert_eq!(
        draft(&view, cx).url,
        "{{host}}/x",
        "cursor lands after the braces"
    );
    assert_eq!(painted(field), [("{{host}}".to_owned(), true)]);
}

/// 11-04: a click between U and R of `{{URL_Middleware}}` and a pick of URL_Member gave
/// `{{URL_Member}}RL_Middleware}}`, and the list held only names starting with the text
/// before the click: none but itself at the end of the name.
#[gpui_kit::test]
fn a_variable_in_place_is_swapped_for_another_whole(cx: &mut TestAppContext) {
    let (ws, path) = workspace("swap-var", "");
    let vars = [
        KeyValue::new("URL_Middleware", "http://m"),
        KeyValue::new("URL_Member", "http://a"),
    ];
    ws.save_env(Some("dev"), &vars, &[]).unwrap();
    let (handle, view) = open(ws, cx);
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("dev".into()))
    });
    show(&view, path, handle, cx);
    type_into(url_id(&view, cx), "{{URL_Middleware}}/x", handle, cx);
    press_n("left", 4, handle, cx);
    assert!(
        labels("URL_Member", handle, cx) > 0,
        "at the end of the name, the others are offered too"
    );
    press("home", handle, cx);
    press_n("right", 3, handle, cx);
    // The list started on URL_Middleware, the one there; URL_Member sorts above it.
    press("up", handle, cx);
    press("enter", handle, cx);
    assert_eq!(draft(&view, cx).url, "{{URL_Member}}/x");
}

/// An undefined name is said beside the tabs, not on a row of its own that came and went
/// while typing; Define opens the environment with the name added and its value ready to
/// type. A pre-request script may set it, so it's only said when nothing could.
#[gpui_kit::test]
fn undefined_variable_is_defined_from_the_request_in_one_step(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("define", cx);
    let before = bounds("req-tab-row", handle, cx);
    paste_url(&view, "{{base}}/x", handle, cx);
    assert_eq!(labels("Undefined: base", handle, cx), 1);
    let warning = bounds("undefined", handle, cx);
    assert_eq!(bounds("req-tab-row", handle, cx).top(), before.top());
    assert!(warning.top() < before.bottom() && warning.bottom() > before.top());
    act(&view, handle, cx, |v, _, _| {
        v.wb.open.as_mut().unwrap().draft.pre_request =
            "pm.variables.set('base', 'http://x')".into();
    });
    assert!(!exists("undefined", handle, cx));
    act(&view, handle, cx, |v, _, _| {
        v.wb.open.as_mut().unwrap().draft.pre_request.clear()
    });
    assert_eq!(labels("Define in dev…", handle, cx), 1);
    click("define", handle, cx);
    input("http://example.test", handle, cx);
    click("env-save", handle, cx);
    let (base, active) = view.read_with(cx, |v, _| {
        (v.wb.vars.get("base").cloned(), v.wb.active_env.clone())
    });
    assert_eq!(base.as_deref(), Some("http://example.test"));
    assert_eq!(active.as_deref(), Some("dev"), "editing keeps the env");
    assert!(!exists("undefined", handle, cx));
}

/// `{{?name}}` is asked for on Send, goes into that request only, and is offered again
/// next time, without ever landing in an environment.
#[gpui_kit::test]
fn prompt_variables_are_asked_for_on_send(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, _) = with_request("prompt", cx);
    let addr = apitool_core::http::tests::echo_server();
    act(&view, handle, cx, |v, _, _| {
        let draft = &mut v.wb.open.as_mut().unwrap().draft;
        draft.url = format!("{addr}/{{{{?id}}}}");
        draft.headers = vec![KeyValue::new("X-Key", "{{ ?api key }}")];
    });
    assert!(!exists("undefined", handle, cx));
    click("send", handle, cx);
    let names = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::Prompt { values, .. }) => values.iter().map(|(n, _)| n.clone()).collect(),
        _ => Vec::new(),
    });
    assert_eq!(names, ["?id", "?api key"], "Send asks first");
    input("7", handle, cx);
    let second = view.read_with(cx, |v, _| v.env_ui.prompts[1].entity_id());
    type_into(second, "k", handle, cx);
    click("prompt-send", handle, cx);
    let text = answered(&view, handle, cx).to_lowercase();
    assert!(
        text.contains("/7 http/1.1") && text.contains("x-key: k"),
        "{text}"
    );
    assert!(!view.read_with(cx, |v, _| v.wb.vars.contains_key("?id")));
    click("send", handle, cx);
    let first = view.read_with(cx, |v, cx| v.env_ui.prompts[0].read(cx).value().to_string());
    assert_eq!(first, "7", "the last answer is offered");
}

/// A request that names a file nobody picked (an import's) asks before it goes, saying
/// which file and where to; Cancel keeps it here, Send lets it go, now and next time.
#[gpui_kit::test]
fn regression_fb20261231a_send_asks_before_a_file_leaves(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, ws) = with_request("upload-asks", cx);
    let file = ws.root.join("id_canary");
    std::fs::write(&file, "CANARY").unwrap();
    let real = apitool_core::uploads::shown(&file.canonicalize().unwrap());
    let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = got.clone();
    let addr = apitool_core::http::tests::serve(move |raw| {
        seen.lock().unwrap().push(raw.to_owned());
        ("200 OK".into(), String::new())
    });
    act(&view, handle, cx, |v, _, _| {
        let draft = &mut v.wb.open.as_mut().unwrap().draft;
        (draft.method, draft.url) = ("POST".into(), format!("http://{addr}/"));
        draft.body = Body::File {
            path: file.display().to_string(),
        };
    });
    let arrived = || {
        (got.lock().unwrap().iter())
            .filter(|r| r.contains("CANARY"))
            .count()
    };
    let send = |cx: &mut TestAppContext| {
        act(&view, handle, cx, |v, _, _| v.wb.response = None);
        click("send", handle, cx);
        until(&view, handle, cx, |v| {
            v.wb.dialog.is_some() || v.wb.pending.is_empty() && v.wb.response.is_some()
        });
    };
    send(cx);
    assert_eq!(arrived(), 0, "sent without being asked");
    assert_eq!(labels(&real, handle, cx), 1, "the full path");
    click("upload-cancel", handle, cx);
    until(&view, handle, cx, |v| v.wb.response.is_some());
    let said = view.read_with(cx, |v, _| {
        v.wb.response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .err()
            .cloned()
    });
    assert!(said.is_some_and(|e| e.contains(&real)));
    assert_eq!(arrived(), 0);

    send(cx);
    click("upload-send", handle, cx);
    until(&view, handle, cx, |v| v.wb.response.is_some());
    assert_eq!(arrived(), 1);
    send(cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.dialog.is_none()),
        "allowed before"
    );
    assert_eq!(arrived(), 2);
}

/// Files dropped on the Body tab, or picked for a part, go without asking.
#[gpui_kit::test]
fn regression_fb20261231a_a_picked_file_is_not_asked_about(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, ws) = with_request("upload-picked", cx);
    let (dropped, chosen) = (ws.root.join("dropped.txt"), ws.root.join("chosen.txt"));
    std::fs::write(&dropped, "DROPPED").unwrap();
    std::fs::write(&chosen, "CHOSEN").unwrap();
    let addr = apitool_core::http::tests::echo_server();
    act(&view, handle, cx, |v, _, _| {
        v.wb.req_tab = ReqTab::Body;
        let draft = &mut v.wb.open.as_mut().unwrap().draft;
        (draft.method, draft.url) = ("POST".into(), addr);
        draft.body = Body::Multipart {
            parts: vec![KeyValue::new("chosen", "")],
        };
    });
    let table = view.read_with(cx, |v, _| v.body.multipart.clone());
    let path = chosen.display().to_string();
    cx.update_window(handle.into(), |_, window, cx| {
        table.update(cx, |t, cx| t.file_picked(0, &path, window, cx))
    })
    .unwrap();
    settle(handle, cx);
    act(&view, handle, cx, |v, window, cx| {
        v.drop_files(&[dropped], window, cx)
    });
    click("send", handle, cx);
    until(&view, handle, cx, |v| {
        v.wb.dialog.is_some() || v.wb.pending.is_empty() && v.wb.response.is_some()
    });
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    let text = answered(&view, handle, cx);
    assert!(
        text.contains("DROPPED") && text.contains("CHOSEN"),
        "{text}"
    );
}

/// A row in the Vars tab, sent as the user would, lands in the selected environment.
#[gpui_kit::test]
fn the_vars_tab_sets_an_environment_variable_from_the_response(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, ws) = with_request("vars", cx);
    let server = apitool_core::http::tests::echo_server();
    paste_url(&view, &format!("{server}/x"), handle, cx);
    act(&view, handle, cx, |v, _, cx| {
        v.pick_req_tab(ReqTab::Vars, cx)
    });
    let key = view.read_with(cx, |v, cx| v.vars.read(cx).field(None, 0));
    type_into(key, "path", handle, cx);
    let value = view.read_with(cx, |v, cx| v.vars.read(cx).field(Some(0), 1));
    type_into(value, "res.body.split(' ')[1]", handle, cx);
    let rows = draft(&view, cx).response_vars;
    assert_eq!(
        (rows[0].key.as_str(), rows[0].value.as_str()),
        ("path", "res.body.split(' ')[1]")
    );
    click("send", handle, cx);
    answered(&view, handle, cx);
    let path = view.read_with(cx, |v, _| v.wb.vars.get("path").cloned());
    assert_eq!(path.as_deref(), Some("/users/x"));
    let saved = ws.env_vars(Some("dev")).unwrap();
    assert_eq!(
        saved.get("path").map(String::as_str),
        Some("/users/x"),
        "kept in dev"
    );
}

/// Text selected in the response body is what its right-click menu copies or stores,
/// here as a new shared global; a plain right-click says how to get there.
#[gpui_kit::test]
fn a_response_selection_is_set_as_a_variable(cx: &mut TestAppContext) {
    let (handle, view, ws) = with_request("resp-set-var", cx);
    let head = apitool_core::http::Response {
        status: 200,
        reason: "OK".into(),
        version: "HTTP/1.1".into(),
        elapsed: Duration::ZERO,
        headers: vec![("content-type".into(), "application/json".into())],
        body: r#"{"token":"abc123"}"#.into(),
        truncated: false,
        sent: Default::default(),
        bytes: None,
    };
    act(&view, handle, cx, |v, _, _| {
        v.wb.response = Some(apitool_core::workbench::response::Shown {
            result: Ok(apitool_core::workbench::response::into_view(head)),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
    });
    right_click("resp-body", handle, cx);
    assert_eq!(labels("Select text to set it as a variable", handle, cx), 1);
    press("escape", handle, cx);
    let select = |handle: Handle, cx: &mut TestAppContext| {
        let b = view.read_with(cx, |v, cx| {
            let body = v.response.read(cx);
            let at = body.value().find("abc123").unwrap();
            body.range_to_bounds(&(at..at + 6)).unwrap()
        });
        let y = b.center().y;
        cx.update_window(handle.into(), |_, window, cx| {
            window.drag(point(b.left() + px(1.), y), point(b.right(), y), cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    select(handle, cx);
    let selected = view.read_with(cx, |v, cx| v.response.read(cx).selected_value().to_string());
    assert_eq!(selected, "abc123");
    assert!(
        cx.read_from_clipboard().is_none(),
        "the selection's text isn't copied"
    );
    right_click("resp-body", handle, cx);
    click_label("Copy", handle, cx);
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("abc123"));
    select(handle, cx);
    right_click("resp-body", handle, cx);
    click_label("Set as variable in Globals", handle, cx);
    click_label("New variable…", handle, cx);
    let asked = view.read_with(cx, |v, _| {
        matches!(&v.wb.dialog, Some(Dialog::Name {
            kind: NameKind::NewVar { env: None, value, secret: true }, ..
        }) if value == "abc123")
    });
    assert!(asked);
    click("name-secret", handle, cx);
    input("token", handle, cx);
    press("enter", handle, cx);
    let (dialog, status) = view.read_with(cx, |v, _| (v.wb.dialog.is_some(), v.wb.status.clone()));
    assert!(!dialog, "{status}");
    let (shared, secret) = ws.load_env(None).unwrap();
    assert_eq!(
        shared,
        [KeyValue::new("token", "abc123")],
        "unticked: shared"
    );
    assert!(secret.is_empty());
}

/// Text selected in the URL bar and right-clicked: encoded and decoded in place, then
/// stored as a new global and as an existing environment variable, in the workspace on
/// disk, with the URL left as it was. Not from the environment editor's own fields: its
/// Save would write back what it loaded, over the value just set.
#[gpui_kit::test]
fn a_selection_is_encoded_decoded_and_stored_as_a_variable(cx: &mut TestAppContext) {
    let (handle, view, ws) = with_request("sel-menu", cx);
    let field = url_id(&view, cx);
    paste_url(&view, "http://h.test/?q=a b", handle, cx);
    let select = |from: usize, n: usize, handle: Handle, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("input", field), cx);
            window.press("home", cx);
            (0..from).for_each(|_| window.press("right", cx));
            (0..n).for_each(|_| window.press("shift-right", cx));
        })
        .unwrap();
        settle(handle, cx);
    };
    let selection =
        |cx: &mut TestAppContext| view.read_with(cx, |v, cx| v.url.read(cx).selected_range());
    let menu = |path: &[&str], handle: Handle, cx: &mut TestAppContext| {
        right_click(("input", field), handle, cx);
        for label in path {
            click_label(label, handle, cx);
        }
    };
    select(17, 3, handle, cx);
    right_click(("input", field), handle, cx);
    assert_eq!(selection(cx), 17..20, "the right-click kept the selection");
    click_label("Encode URI component", handle, cx);
    assert_eq!(url(&view, cx), "http://h.test/?q=a%20b");
    // What was encoded stays selected, so it decodes right back.
    menu(&["Decode URI component"], handle, cx);
    assert_eq!(url(&view, cx), "http://h.test/?q=a b");

    menu(&["Set as variable in Globals", "New variable…"], handle, cx);
    let asked = view.read_with(cx, |v, _| {
        matches!(&v.wb.dialog, Some(Dialog::Name {
            kind: NameKind::NewVar { env: None, value, secret: true }, ..
        }) if value == "a b")
    });
    assert!(asked);
    input("q", handle, cx);
    press("enter", handle, cx);
    let (dialog, status) = view.read_with(cx, |v, _| (v.wb.dialog.is_some(), v.wb.status.clone()));
    assert!(!dialog, "{status}");
    let (shared, secret) = ws.load_env(None).unwrap();
    assert!(shared.is_empty(), "a new value stays on this machine");
    assert_eq!(secret, [KeyValue::new("q", "a b")]);

    select(7, 6, handle, cx);
    menu(&["Set as variable in dev", "host"], handle, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.vars["host"].clone()),
        "h.test"
    );
    let (shared, secret) = ws.load_env(Some("dev")).unwrap();
    assert_eq!(shared, [KeyValue::new("host", "h.test")], "still shared");
    assert!(secret.is_empty());
    assert_eq!(
        url(&view, cx),
        "http://h.test/?q=a b",
        "the URL is left as it was"
    );

    act(&view, handle, cx, |v, w, cx| {
        v.edit_env(Some("dev".into()), &[], w, cx)
    });
    let value = view.read_with(cx, |v, cx| v.env_ui.shared.read(cx).field(Some(0), 1));
    right_click(("var-field", value.as_u64() as usize), handle, cx);
    assert_eq!(labels("Cut", handle, cx), 1, "the menu is open");
    assert_eq!(labels("Set as variable in dev", handle, cx), 0);
    assert_eq!(labels("Set as variable in Globals", handle, cx), 0);
}

/// A folder's variable may be made of its collection's, and an environment's of a
/// global: neither is marked as if it were nowhere. Variables paste in bulk as headers
/// do; hidden secrets don't, the text would show them.
#[gpui_kit::test]
fn scope_variables_see_the_scopes_above_and_edit_in_bulk(cx: &mut TestAppContext) {
    let (ws, _) = workspace("scope-vars", "");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let users = ws.create_folder(&api, "users").unwrap();
    for (dir, var) in [
        (&api, KeyValue::new("base", "http://x.test")),
        (&users, KeyValue::new("url", "{{base}}/users")),
    ] {
        let mut f = ws.load_folder(dir).unwrap();
        f.vars = vec![var];
        ws.save_folder(dir, &f).unwrap();
    }
    ws.save_env(None, &[KeyValue::new("g", "1")], &[]).unwrap();
    let secret = [KeyValue::new("s", "hidden")];
    ws.save_env(Some("dev"), &[KeyValue::new("e", "{{g}}+1")], &secret)
        .unwrap();
    let (handle, view) = open(ws, cx);
    act(&view, handle, cx, |v, _, _| v.wb.open_folder_editor(users));
    let url = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).field(Some(0), 1));
    assert_eq!(painted(url), [("{{base}}".to_owned(), true)]);
    click_id(gpui_kit::SharedString::from("folder-vars-bulk"), handle, cx);
    let bulk = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).bulk().unwrap());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", bulk), cx);
        window.press("secondary-a", cx);
        window.input("url: {{base}}/v2\n//debug: 1", cx);
    })
    .unwrap();
    settle(handle, cx);
    let debug = KeyValue {
        enabled: false,
        ..KeyValue::new("debug", "1")
    };
    let vars = view.read_with(cx, |v, _| v.wb.folder_editor().unwrap().folder.vars.clone());
    assert_eq!(vars, [KeyValue::new("url", "{{base}}/v2"), debug]);

    act(&view, handle, cx, |v, w, cx| {
        v.edit_env(Some("dev".into()), &[], w, cx)
    });
    let e = view.read_with(cx, |v, cx| v.env_ui.shared.read(cx).field(Some(0), 1));
    assert_eq!(painted(e), [("{{g}}".to_owned(), true)]);
    let id = |s: &'static str| gpui_kit::SharedString::from(s);
    assert!(exists(id("env-shared-bulk"), handle, cx));
    assert!(
        !exists(id("env-secret-bulk"), handle, cx),
        "the secrets are hidden"
    );
}

/// A collection's variable stands in for the environment's in the requests inside, set
/// and saved on its page without touching a request's unsaved edits.
#[gpui_kit::test]
fn folder_variables_reach_the_requests_inside_without_touching_their_edits(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (ws, _) = workspace("folder", "");
    let dir = ws.create_folder(&ws.collections(), "api").unwrap();
    let path = ws.create_request(&dir, "r").unwrap();
    let mut req = ws.load_request(&path).unwrap();
    req.url = "{{base}}/x".into();
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws.clone(), cx);
    show(&view, path, handle, cx);
    assert_eq!(labels("Undefined: base", handle, cx), 1);
    // The environment's value only stands in until the collection sets its own.
    let env = [KeyValue::new("base", "http://127.0.0.1:1")];
    ws.save_env(Some("dev"), &env, &[]).unwrap();
    act(&view, handle, cx, |v, _, _| {
        v.wb.set_env(Some("dev".into()))
    });
    assert!(!exists("undefined", handle, cx));
    let header = KeyValue::new("X-Draft", "1");
    act(&view, handle, cx, |v, _, _| {
        v.wb.open
            .as_mut()
            .unwrap()
            .draft
            .headers
            .push(header.clone())
    });
    click_id(("crumb", 0usize), handle, cx);
    let key = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).field(None, 0));
    type_into(key, "base", handle, cx);
    let host = apitool_core::http::tests::echo_server();
    let value = view.read_with(cx, |v, cx| v.folder_ui.vars.read(cx).field(Some(0), 1));
    type_into(value, host.trim_end_matches("/users"), handle, cx);
    press("secondary-s", handle, cx);
    let saved = view.read_with(cx, |v, _| {
        let ed = v.wb.folder_editor().unwrap();
        ed.folder == ed.saved
    });
    assert!(saved, "saved, and the page stays");
    click_id(("folder-chip-close", 0usize), handle, cx);
    assert!(!exists("undefined", handle, cx));
    assert!(
        draft(&view, cx).headers.contains(&header),
        "unsaved edits kept"
    );
    let base = view.read_with(cx, |v, _| v.wb.all_vars()["base"].clone());
    assert!(!base.ends_with(":1"), "the collection's base wins: {base}");
    click("send", handle, cx);
    let text = answered(&view, handle, cx);
    assert!(text.to_lowercase().starts_with("get /x "), "{text}");
}

/// An environment's Settings reach every request sent under it, as a folder's do:
/// turning TLS checks off for a self-signed dev server is done once, there.
#[gpui_kit::test]
fn an_environments_settings_reach_its_requests(cx: &mut TestAppContext) {
    let (handle, view, ws) = with_request("env-settings", cx);
    click("env-picker", handle, cx);
    click_label("Edit dev", handle, cx);
    click_id(("env-tab", 5usize), handle, cx);
    let down = gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-250.)));
    cx.update_window(handle.into(), |_, window, cx| {
        window.scroll("env-body", down, cx)
    })
    .unwrap();
    settle(handle, cx);
    let row = bounds("env-settings-row-verify-tls", handle, cx);
    assert!(
        row.size.height < px(70.),
        "a narrow card squeezed the hint into a column: {row:?}"
    );
    click("env-settings-verify-tls", handle, cx);
    click("env-save", handle, cx);
    let scope = ws.load_scope(Some("dev")).unwrap();
    assert!(!scope.settings.verify_tls, "saved with the environment");
    assert!(!draft(&view, cx).inherited.settings.verify_tls);
}
