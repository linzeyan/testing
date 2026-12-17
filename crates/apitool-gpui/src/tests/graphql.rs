use std::time::Duration;

use apitool_core::graphql;
use apitool_core::model::{Body, METHODS};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ClipboardItem, ElementId, Entity, EntityId, ScrollDelta, TestAppContext,
    point, px,
};

use super::body::{Handle, exists, menu_item, on_body_tab, paste_into};
use super::{click, click_id, draft, press, settle, type_into};
use crate::window::ApiWindow;

fn query_of(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    match draft(view, cx).body {
        Body::GraphQL { query, .. } => query,
        body => panic!("not GraphQL: {body:?}"),
    }
}

fn variables_of(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    match draft(view, cx).body {
        Body::GraphQL { variables, .. } => variables,
        body => panic!("not GraphQL: {body:?}"),
    }
}

fn graphql(query: &str) -> Body {
    Body::GraphQL {
        query: query.into(),
        variables: String::new(),
    }
}

/// Picks `method` from the method menu, as a user does.
fn pick_method(method: &str, handle: Handle, cx: &mut TestAppContext) {
    click("method", handle, cx);
    let at = METHODS.iter().position(|m| *m == method).unwrap();
    let graphql = METHODS.iter().position(|m| *m == "GRAPHQL").unwrap();
    // The separator above GraphQL is a row of the menu too.
    menu_item(at + usize::from(at >= graphql), handle, cx);
}

fn query_editor(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> EntityId {
    view.read_with(cx, |v, _| v.gql.query.entity_id())
}

fn with_sample_schema(view: &Entity<ApiWindow>, cx: &mut TestAppContext) {
    view.update(cx, |v, cx| {
        v.wb.explorer.schema = Some(graphql::parse(&graphql::tests::sample()));
        cx.notify();
    });
}

/// Scrolls `pane` until `id` is wholly in sight, then clicks it.
fn click_in(pane: &'static str, id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) {
    let id = id.into();
    for _ in 0..40 {
        let place = cx
            .update_window(handle.into(), |_, window, _| {
                let target = window.find(id.clone()).bounds();
                let pane = window.find(pane).bounds();
                let inside = target.top() >= pane.top() && target.bottom() <= pane.bottom();
                let step = (pane.size.height / 2.).min(px(120.));
                (!inside).then(|| {
                    if target.top() < pane.top() {
                        step
                    } else {
                        -step
                    }
                })
            })
            .unwrap();
        let Some(dy) = place else {
            break;
        };
        cx.update_window(handle.into(), |_, window, cx| {
            window.scroll(pane, ScrollDelta::Pixels(point(px(0.), dy)), cx)
        })
        .unwrap();
        settle(handle, cx);
    }
    click_id(id, handle, cx);
}

fn label_of(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> String {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| {
        window.find(id).label().map(|l| l.to_string())
    })
    .unwrap()
    .unwrap_or_default()
}

/// GraphQL is a request type, not a body type; leaving it sends the query as the JSON
/// that goes out, and coming back gives the query again rather than an empty one.
#[gpui_kit::test]
fn graphql_is_a_request_type_and_switching_keeps_the_query(cx: &mut TestAppContext) {
    let (handle, view, _) = on_body_tab("gql-switch", "POST", Body::None, cx);
    assert!(
        exists(("body-kind", 5usize), handle, cx),
        "Binary is a body type"
    );
    assert!(
        !exists(("body-kind", 6usize), handle, cx),
        "no GraphQL body type"
    );
    pick_method("GRAPHQL", handle, cx);
    let query = "{ me { id } }";
    paste_into(query_editor(&view, cx), query, handle, cx);
    assert_eq!(query_of(&view, cx), query);
    pick_method("POST", handle, cx);
    let body = draft(&view, cx).body;
    assert!(
        matches!(&body, Body::Json { text } if text.contains(r#""query": "{ me { id } }""#)),
        "{body:?}"
    );
    pick_method("GRAPHQL", handle, cx);
    assert_eq!(query_of(&view, cx), query);
}

/// A document of several operations runs only the named one: the picker shows which,
/// and only then, since a lone operation needs no name.
#[gpui_kit::test]
fn the_operation_to_run_is_picked_when_the_query_holds_several(cx: &mut TestAppContext) {
    let body = graphql("query A { a }");
    let (handle, view, _) = on_body_tab("gql-operation", "GRAPHQL", body, cx);
    assert!(
        !exists("gql-operation", handle, cx),
        "one operation needs no picker"
    );
    let both = "query A { a }\nmutation B { b }";
    paste_into(query_editor(&view, cx), both, handle, cx);
    assert_eq!(label_of("gql-operation", handle, cx), "A");
    view.update(cx, |v, _| {
        let o = v.wb.open.as_mut().unwrap();
        o.saved = o.draft.clone();
    });
    click("gql-operation", handle, cx);
    menu_item(1, handle, cx);
    assert_eq!(draft(&view, cx).operation, "B");
    assert_eq!(label_of("gql-operation", handle, cx), "B");
    // An edit like any other, saved with the request.
    assert!(view.read_with(cx, |v, _| v.wb.open.as_ref().unwrap().dirty()));
}

/// A one-line query (pasted from devtools) is laid out on a click, and the editor
/// reaches down to the variables instead of stopping short above empty space.
#[gpui_kit::test]
fn a_graphql_query_is_beautified_and_reaches_the_divider(cx: &mut TestAppContext) {
    let body = graphql("{ a { b } }");
    let (handle, view, _) = on_body_tab("gql-beautify", "GRAPHQL", body, cx);
    click("gql-beautify", handle, cx);
    assert_eq!(query_of(&view, cx), "{\n  a {\n    b\n  }\n}");
    let editor = query_editor(&view, cx);
    let (editor, variables, pane) = cx
        .update_window(handle.into(), |_, window, _| {
            let editor = window.find(("input", editor)).bounds();
            let pane = window.find("request-pane").bounds();
            (editor, window.find("gql-variables-label").bounds(), pane)
        })
        .unwrap();
    let gap = variables.top() - editor.bottom();
    assert!(gap < px(36.), "{gap:?}: {editor:?} {variables:?}");
    let below = pane.bottom() - variables.top();
    assert!(editor.size.height > below, "{editor:?} {below:?}");
}

/// Field names come from the fetched schema while typing, as in Postman: Enter takes the
/// one offered, and once a name is typed out Enter is a new line again.
#[gpui_kit::test]
fn graphql_fields_complete_while_typing(cx: &mut TestAppContext) {
    let (handle, view, _) = on_body_tab("gql-complete", "POST", Body::None, cx);
    pick_method("GRAPHQL", handle, cx);
    with_sample_schema(&view, cx);
    let editor = query_editor(&view, cx);
    // Pasted, so the editor doesn't close the brace for us.
    paste_into(editor, "{ ", handle, cx);
    let typed = |text: &str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| window.input(text, cx))
            .unwrap();
        settle(handle, cx);
    };
    typed("us", cx);
    assert!(exists("completion-menu", handle, cx), "users is offered");
    press("enter", handle, cx);
    assert_eq!(query_of(&view, cx), "{ users");
    cx.write_to_clipboard(ClipboardItem::new_string(" { ".into()));
    press("secondary-v", handle, cx);
    typed("na", cx);
    press("enter", handle, cx);
    assert_eq!(query_of(&view, cx), "{ users { name");
    press("enter", handle, cx);
    assert_eq!(query_of(&view, cx), "{ users { name\n");
}

/// The explorer reads the server's schema and writes the query: a click on a root field
/// starts a query declaring its arguments, a click deeper adds just that path, and with
/// Add off a root field starts it over.
#[gpui_kit::test]
fn graphql_schema_explorer_writes_the_query(cx: &mut TestAppContext) {
    // The schema comes from the workbench's tokio thread, as in the app.
    cx.executor().allow_parking();
    let url = apitool_core::http::tests::json_server(graphql::tests::sample());
    let (handle, view, path) = on_body_tab("gql-explorer", "POST", Body::None, cx);
    pick_method("GRAPHQL", handle, cx);
    view.update(cx, |v, _| v.wb.open.as_mut().unwrap().draft.url = url);
    settle(handle, cx);
    click("gql-fetch", handle, cx);
    for _ in 0..300 {
        settle(handle, cx);
        if view.read_with(cx, |v, _| !v.wb.explorer.loading) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let fetched = view.read_with(cx, |v, _| v.wb.explorer.schema.clone());
    assert!(matches!(fetched, Some(Ok(_))), "{fetched:?}");
    // A field's ▸ opens the fields of what it returns, and theirs in turn.
    assert!(!exists("gql-field:Query/users/role", handle, cx));
    click_in("gql-schema", "gql-open:Query/users", handle, cx);
    click_in("gql-schema", "gql-open:Query/users/role", handle, cx);
    assert!(exists("gql-field:Query/users/role/ADMIN", handle, cx));
    // Every type is there to look at, inputs and enums too.
    click_in("gql-schema", "gql-section:types", handle, cx);
    click_in("gql-schema", "gql-section:type/UserInput", handle, cx);
    assert!(exists("gql-field:type/UserInput/name", handle, cx));

    click_in("gql-schema", "gql-field:Query/user", handle, cx);
    let query = query_of(&view, cx);
    assert!(query.starts_with("query User($id: ID!) {"), "{query}");
    // A new variable comes with a random value of its type, to send as it is.
    let value = |text: &str, name: &str| {
        let members = graphql::members(text).unwrap();
        members.into_iter().find(|m| m.0 == name).unwrap().1
    };
    let id = value(&variables_of(&view, cx), "id");
    assert_eq!(id.len(), 38, "a quoted UUID: {id}");
    // Further down, a click adds just that field's path, its root's argument declared;
    // an enum's value isn't a field to add.
    click_in("gql-schema", "gql-field:Query/users/role", handle, cx);
    click_in("gql-schema", "gql-field:Query/users/role/ADMIN", handle, cx);
    let query = query_of(&view, cx);
    assert!(
        query.starts_with("query User($id: ID!, $first: Int) {"),
        "{query}"
    );
    assert!(
        query.ends_with("  users(first: $first) {\n    role\n  }\n}\n"),
        "{query}"
    );
    let variables = variables_of(&view, cx);
    assert_eq!(
        value(&variables, "id"),
        id,
        "the earlier one is the user's by now"
    );
    assert!(
        value(&variables, "first").parse::<u64>().is_ok(),
        "{variables}"
    );
    // Another root field joins the query too: one query asks for several.
    click_in("gql-schema", "gql-field:Query/version", handle, cx);
    let both = query_of(&view, cx);
    assert!(
        both.contains("  user(id: $id) {") && both.ends_with("  }\n  version\n}\n"),
        "{both}"
    );
    // Unticked, a root field starts it over, and that's kept.
    click_in("gql-schema", "gql-add", handle, cx);
    click_in("gql-schema", "gql-field:Query/version", handle, cx);
    assert_eq!(query_of(&view, cx), "query Version {\n  version\n}\n");
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_state().gql_replace);
    assert!(kept, "{path:?}");
}

/// Postman and Bruno take argument values in fields, not as hand-written JSON: each
/// declared variable gets a row taking its type's values, written into the JSON.
#[gpui_kit::test]
fn graphql_variables_fill_in_as_a_form(cx: &mut TestAppContext) {
    let query = "query Q($id: ID!, $first: Int = 10, $role: Role, $input: UserInput, \
        $on: Boolean) { user(id: $id) { id } }";
    let (handle, view, _) = on_body_tab("gql-vars", "GRAPHQL", graphql(query), cx);
    with_sample_schema(&view, cx);
    settle(handle, cx);
    let field = |path: &[&str], cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| v.gql.var_field(path))
            .unwrap_or_else(|| panic!("no field for {path:?}"))
    };
    let id = field(&["id"], cx);
    click_in("gql-vars-scroll", ("input", id), handle, cx);
    type_into(id, "u1", handle, cx);
    assert_eq!(variables_of(&view, cx), "{\n  \"id\": \"u1\"\n}");
    // A number goes in unquoted, a variable too, so it arrives a number; the default
    // shows until then.
    let first = field(&["first"], cx);
    let hint = cx
        .update_window(handle.into(), |_, window, _| {
            window
                .find(("input", first))
                .placeholder()
                .map(str::to_owned)
        })
        .unwrap();
    assert_eq!(hint.as_deref(), Some("10 (default)"));
    click_in("gql-vars-scroll", ("input", first), handle, cx);
    type_into(first, "{{n}}", handle, cx);
    click_in("gql-vars-scroll", "gql-choice:role", handle, cx);
    menu_item(1, handle, cx);
    click_in("gql-vars-scroll", "gql-choice:on", handle, cx);
    menu_item(1, handle, cx);
    let variables = variables_of(&view, cx);
    assert!(variables.contains("\"role\": \"ADMIN\""), "{variables}");
    assert!(variables.contains("\"on\": true"), "{variables}");
    assert!(variables.contains("\"first\": {{n}}"), "{variables}");

    // An input object lists every field of its type before it has a value, as
    // Postman's does: ticked ones are sent.
    let ticked = |key: &str, handle: Handle, cx: &mut TestAppContext| {
        let id = format!("gql-tick:{key}");
        cx.update_window(handle.into(), |_, window, _| window.find(id).checked())
            .unwrap()
    };
    for key in ["input.name", "input.email", "input.friend"] {
        assert_eq!(ticked(key, handle, cx), Some(false), "{key}");
    }
    // Filled in from the schema with random values of their types (an email for
    // `email`): what it requires and its scalars. The input inside stays unticked.
    click_in("gql-vars-scroll", "gql-fill:input", handle, cx);
    let input = |cx: &mut TestAppContext| -> serde_json::Value {
        let members = graphql::members(&variables_of(&view, cx)).unwrap();
        let raw = &members.iter().find(|m| m.0 == "input").unwrap().1;
        serde_json::from_str(raw).unwrap()
    };
    let filled = input(cx);
    assert!(
        filled["name"].as_str().is_some_and(|n| !n.is_empty()),
        "{filled}"
    );
    assert!(
        filled["email"].as_str().is_some_and(|e| e.contains('@')),
        "{filled}"
    );
    assert!(filled.get("friend").is_none(), "{filled}");
    assert_eq!(ticked("input.name", handle, cx), Some(true));
    assert_eq!(ticked("input.friend", handle, cx), Some(false));
    assert_eq!(
        label_of("gql-fill:input", handle, cx),
        "Leave it out",
        "filled"
    );
    // Cleared, a ticked field is still sent, empty: unticking is what leaves it out.
    let name = field(&["input", "name"], cx);
    click_in("gql-vars-scroll", ("input", name), handle, cx);
    press("secondary-a", handle, cx);
    press("backspace", handle, cx);
    assert_eq!(input(cx)["name"], "", "{}", input(cx));
    // Ticked, the input inside fills in and lists its own fields; unticked, a field
    // goes out of the value. The rest of the JSON stays as typed.
    click_in("gql-vars-scroll", "gql-tick:input.friend", handle, cx);
    assert!(input(cx)["friend"]["name"].is_string(), "{}", input(cx));
    assert!(exists("gql-tick:input.friend.name", handle, cx));
    click_in("gql-vars-scroll", "gql-tick:input.email", handle, cx);
    assert!(input(cx).get("email").is_none(), "{}", input(cx));
    let variables = variables_of(&view, cx);
    assert!(variables.contains("\"first\": {{n}},"), "{variables}");
    // Fill in values off: a field ticked starts empty, and that's kept.
    click("gql-fill", handle, cx);
    click_in("gql-vars-scroll", "gql-tick:input.email", handle, cx);
    assert_eq!(input(cx)["email"], "");
    assert!(view.read_with(cx, |v, _| v.wb.ws.load_state().gql_blank));
    // Emptied, a variable is left out.
    let id = field(&["id"], cx);
    click_in("gql-vars-scroll", ("input", id), handle, cx);
    press("secondary-a", handle, cx);
    press("backspace", handle, cx);
    let variables = variables_of(&view, cx);
    assert!(!variables.contains("\"id\""), "{variables}");
    // One the query doesn't declare can be removed.
    let stale = "{\"old\": 1, \"first\": 2}";
    click("gql-vars-json", handle, cx);
    paste_into(
        view.read_with(cx, |v, _| v.gql.variables.entity_id()),
        stale,
        handle,
        cx,
    );
    click("gql-vars-form", handle, cx);
    click_in("gql-vars-scroll", "gql-remove:old", handle, cx);
    assert_eq!(variables_of(&view, cx), "{\n  \"first\": 2\n}");
    // The JSON stays a click away.
    click("gql-vars-json", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.explorer.vars_json));
}
