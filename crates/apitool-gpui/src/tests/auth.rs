use std::sync::{Arc, Mutex};
use std::time::Duration;

use apitool_core::model::{Auth, Folder, Request, Scope};
use apitool_core::workbench::tabs::{FolderTab, ReqTab};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, SharedString, TestAppContext, WindowHandle};

use super::{click_id, draft, open, paste_url, settle, show, type_into, workspace};
use crate::window::ApiWindow;

pub(crate) fn edit_draft(
    view: &Entity<ApiWindow>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut Request),
) {
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            f(&mut v.wb.open.as_mut().unwrap().draft);
            v.sync(window, cx);
        })
    })
    .unwrap();
    settle(handle, cx);
}

pub(crate) fn tab(
    view: &Entity<ApiWindow>,
    tab: ReqTab,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    view.update(cx, |v, cx| v.pick_req_tab(tab, cx));
    settle(handle, cx);
}

/// Opens the menu of button `id` and picks its row `ix` (separators count).
pub(crate) fn pick(id: &str, ix: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    click_id(SharedString::from(id.to_owned()), handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

pub(crate) fn found(
    id: impl Into<gpui_kit::ElementId>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

/// Clicks Send and waits for the answer; its status, if one came.
pub(crate) fn send(
    view: &Entity<ApiWindow>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> Option<u16> {
    view.update(cx, |v, _| v.wb.response = None);
    click_id("send", handle, cx);
    for _ in 0..500 {
        settle(handle, cx);
        let done = view.read_with(cx, |v, _| {
            v.wb.pending.is_empty() && v.wb.response.is_some()
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    view.read_with(cx, |v, _| {
        Some(v.wb.response.as_ref()?.result.as_ref().ok()?.head.status)
    })
}

fn auth_field(view: &Entity<ApiWindow>, key: &str, cx: &mut TestAppContext) -> gpui_kit::EntityId {
    view.read_with(cx, |v, cx| v.auth.read(cx).field(key))
        .unwrap_or_else(|| panic!("no {key} field"))
}

fn fill(
    view: &Entity<ApiWindow>,
    fields: &[(&str, &str)],
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    for (key, text) in fields {
        type_into(auth_field(view, key, cx), text, handle, cx);
    }
}

/// The kinds in the type menu, in its order.
const BEARER: usize = 2;
const BASIC: usize = 3;
const DIGEST: usize = 4;
const OAUTH2: usize = 5;
const API_KEY: usize = 6;
const AWS: usize = 7;
const OAUTH1: usize = 8;
const JWT: usize = 9;
const HAWK: usize = 10;
const EDGEGRID: usize = 11;
const NTLM: usize = 12;

/// Each auth type, filled in on the Auth tab, signs what Send puts on the wire: a field
/// that didn't reach the draft, or a type the menu mislabels, would send nothing or the
/// wrong scheme, and the server says 401.
#[gpui_kit::test]
fn every_auth_type_filled_in_signs_what_send_sends(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let addr = apitool_core::http::tests::serve(move |req| {
        log.lock().unwrap().push(req.to_owned());
        let digest = req.contains("\r\nauthorization: Digest ");
        match req.contains(" /digest ") && !digest {
            true => (
                "401 Unauthorized\r\nwww-authenticate: Digest realm=\"r\", qop=\"auth\", nonce=\"n1\"".into(),
                String::new(),
            ),
            false => ("200 OK".into(), "{}".into()),
        }
    });
    let (ntlm, _) = apitool_core::ntlm::tests::iis("pw");
    let (ws, _) = workspace("auth-kinds", "http://127.0.0.1:1/unused");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let folder = Folder {
        scope: Scope {
            auth: Auth::Bearer {
                token: "from-folder".into(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    ws.save_folder(&api, &folder).unwrap();
    let path = ws.create_request(&api, "signed").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    paste_url(&view, &format!("http://{addr}/plain"), handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    let last = || seen.lock().unwrap().last().cloned().unwrap_or_default();

    assert!(matches!(draft(&view, cx).auth, Auth::Inherit));
    assert_eq!(send(&view, handle, cx), Some(200));
    assert!(
        last().contains("\r\nauthorization: Bearer from-folder\r\n"),
        "{}",
        last()
    );
    pick("auth-kind", 1, handle, cx);
    assert_eq!(send(&view, handle, cx), Some(200));
    assert!(
        !last().contains("\r\nauthorization:"),
        "No auth: {}",
        last()
    );

    type Case<'a> = (usize, &'a [(&'a str, &'a str)], &'a str);
    let cases: &[Case] = &[
        (BEARER, &[("token", "t0k")], "authorization: Bearer t0k\r\n"),
        (
            BASIC,
            &[("username", "u"), ("password", "p")],
            "authorization: Basic dTpw\r\n",
        ),
        (
            AWS,
            &[
                ("aws-access", "AKID"),
                ("aws-secret", "SK"),
                ("aws-region", "eu-west-1"),
                ("aws-service", "execute-api"),
            ],
            "authorization: AWS4-HMAC-SHA256 Credential=AKID/",
        ),
        (
            OAUTH1,
            &[("o1-consumer-key", "ck"), ("o1-secret", "cs")],
            "oauth_consumer_key=\"ck\"",
        ),
        (JWT, &[("jwt-secret", "s3")], "authorization: Bearer ey"),
        (
            HAWK,
            &[("hawk-id", "hid"), ("hawk-key", "hk")],
            "authorization: Hawk id=\"hid\"",
        ),
        (
            EDGEGRID,
            &[
                ("eg-access", "at"),
                ("eg-client", "ct"),
                ("eg-secret", "cs"),
            ],
            "authorization: EG1-HMAC-SHA256 client_token=ct;access_token=at;",
        ),
    ];
    for (kind, fields, want) in cases {
        pick("auth-kind", *kind, handle, cx);
        fill(&view, fields, handle, cx);
        assert_eq!(send(&view, handle, cx), Some(200), "{want}");
        assert!(last().contains(want), "{want}: {}", last());
    }

    pick("auth-kind", API_KEY, handle, cx);
    fill(&view, &[("key", "X-Key"), ("value", "v1")], handle, cx);
    send(&view, handle, cx);
    assert!(last().contains("\r\nx-key: v1\r\n"), "{}", last());
    click_id((SharedString::from("auth-apikey-in"), 1usize), handle, cx);
    send(&view, handle, cx);
    assert!(last().starts_with("GET /plain?X-Key=v1 "), "{}", last());

    paste_url(&view, &format!("http://{addr}/digest"), handle, cx);
    pick("auth-kind", DIGEST, handle, cx);
    fill(&view, &[("username", "u"), ("password", "p")], handle, cx);
    assert_eq!(send(&view, handle, cx), Some(200));
    assert!(
        last().contains("authorization: Digest username=\"u\""),
        "{}",
        last()
    );

    paste_url(&view, &ntlm, handle, cx);
    pick("auth-kind", NTLM, handle, cx);
    fill(
        &view,
        &[("username", "DOM\\user"), ("password", "pw")],
        handle,
        cx,
    );
    assert_eq!(send(&view, handle, cx), Some(200), "NTLM signed in");
}

/// An OAuth token outlives the window: saved to the workspace once granted, so the
/// next start doesn't sign in again. The Auth tab shows it (found from the variables
/// the grant was sent with), and Forget drops it from the workspace too.
#[gpui_kit::test]
fn a_granted_oauth_token_is_saved_to_the_workspace(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let provider = apitool_core::http::tests::serve(|_| {
        (
            "200 OK\r\ncontent-type: application/json".into(),
            r#"{"access_token":"gpui-1","expires_in":3600}"#.into(),
        )
    });
    let (ws, path) = workspace("oauth-keep", &apitool_core::http::tests::echo_server());
    let (handle, view) = open(ws, cx);
    view.update(cx, |v, _| v.wb.set_var(None, "cid", "gpui", false).unwrap());
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    pick("auth-kind", OAUTH2, handle, cx);
    let token_url = format!("http://{provider}/token");
    fill(
        &view,
        &[("o2-token-url", &token_url), ("o2-client-id", "{{cid}}")],
        handle,
        cx,
    );
    assert_eq!(send(&view, handle, cx), Some(200));
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_tokens());
    assert!(kept.contains("gpui-1"), "{kept}");

    assert!(found("auth-token-forget", handle, cx), "the token shows");
    // Its row is at the pane's bottom edge, above the status bar.
    let down =
        gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-3000.)));
    cx.update_window(handle.into(), |_, window, cx| {
        window.scroll("request-pane", down, cx)
    })
    .unwrap();
    settle(handle, cx);
    click_id("auth-token-forget", handle, cx);
    assert!(!found("auth-token-forget", handle, cx));
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_tokens());
    assert!(!kept.contains("gpui-1"), "{kept}");
    // Picked under the secret, for providers that take the client only that way.
    click_id((SharedString::from("auth-client-auth"), 1usize), handle, cx);
    assert!(matches!(&draft(&view, cx).auth, Auth::OAuth2(o) if o.basic_auth));
}

/// The authorization code grant signs in in a browser: it asks where (Auth URL) and
/// where the browser comes back to (Redirect URI), which client credentials has no use for.
#[gpui_kit::test]
fn the_authorization_code_grant_asks_for_where_to_sign_in(cx: &mut TestAppContext) {
    let (ws, path) = workspace("oauth-code", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    pick("auth-kind", OAUTH2, handle, cx);
    let shown = |key: &str, cx: &mut TestAppContext| {
        let id = view.read_with(cx, |v, cx| v.auth.read(cx).field(key));
        id.is_some_and(|id| found(("input", id), handle, cx))
    };
    assert!(!shown("o2-auth-url", cx) && !shown("o2-redirect", cx));
    click_id((SharedString::from("auth-grant"), 2usize), handle, cx);
    assert!(matches!(
        &draft(&view, cx).auth,
        Auth::OAuth2(o) if o.grant == apitool_core::model::Grant::AuthorizationCode
    ));
    assert!(shown("o2-auth-url", cx) && shown("o2-redirect", cx));
}

/// "Inherit from parent" says where the auth comes from, and its link opens the nearest
/// folder that sets it (a collection, not the request's own folder) on its Auth tab.
#[gpui_kit::test]
fn inherited_auth_opens_the_folder_that_sets_it(cx: &mut TestAppContext) {
    let (ws, _) = workspace("inherit-link", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let users = ws.create_folder(&api, "users").unwrap();
    let folder = Folder {
        scope: Scope {
            auth: Auth::Bearer { token: "t".into() },
            ..Default::default()
        },
        ..Default::default()
    };
    ws.save_folder(&api, &folder).unwrap();
    let r = ws.create_request(&users, "r").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, r, handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    click_id("auth-source", handle, cx);
    let (dir, at) = view.read_with(cx, |v, _| {
        let ed = v.wb.folder_editor().unwrap();
        (ed.dir.clone(), ed.tab)
    });
    assert_eq!(dir, api);
    assert!(at == FolderTab::Auth);
}

/// Each kind offers the auth types its client can send: MQTT signs in with Basic only,
/// and Digest and NTLM need an HTTP challenge a stream never answers.
#[gpui_kit::test]
fn each_kind_offers_the_auth_types_it_can_send(cx: &mut TestAppContext) {
    let (ws, path) = workspace("auth-offered", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    let offered = |method: &str, cx: &mut TestAppContext| {
        edit_draft(&view, handle, cx, |d| {
            d.method = method.into();
            d.auth = Auth::Inherit;
        });
        let mut kinds = Vec::new();
        for ix in 0.. {
            click_id(SharedString::from("auth-kind"), handle, cx);
            let item = cx
                .update_window(handle.into(), |_, window, _| {
                    window.within("popup-menu").try_find(ix).is_some()
                })
                .unwrap();
            if !item {
                cx.update_window(handle.into(), |_, window, cx| window.press("escape", cx))
                    .unwrap();
                settle(handle, cx);
                break;
            }
            cx.update_window(handle.into(), |_, window, cx| {
                window.within("popup-menu").click(ix, cx)
            })
            .unwrap();
            settle(handle, cx);
            kinds.push(apitool_core::workbench::forms::auth_label(
                &draft(&view, cx).auth,
            ));
        }
        kinds
    };
    assert_eq!(
        offered("MQTT", cx),
        ["Inherit from parent", "No auth", "Basic auth"]
    );
    let ws = offered("WS", cx);
    assert!(
        ws.contains(&"Bearer token") && ws.contains(&"Basic auth"),
        "{ws:?}"
    );
    assert!(
        !ws.contains(&"Digest auth") && !ws.contains(&"NTLM"),
        "{ws:?}"
    );
    assert_eq!(offered("GET", cx).len(), 13);
}
