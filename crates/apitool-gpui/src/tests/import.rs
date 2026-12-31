use std::path::{Path, PathBuf};

use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::editor::Format;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Entity, ExternalPaths, FileDropEvent, PlatformInput, TestAppContext,
    WindowHandle,
};

use super::{click, open, press, settle, workspace};
use crate::window::ApiWindow;

/// Drops `path` on the import dialog, as Finder does: the pointer comes over the
/// window first.
fn drop_on_dialog(path: &Path, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.hover("paste-import", cx);
        // The dialog's backdrop covers the window and takes the drop.
        let position = window.find("paste-import").bounds().center();
        let paths = ExternalPaths(vec![path.to_path_buf()].into());
        window.dispatch_event(
            PlatformInput::FileDrop(FileDropEvent::Entered { position, paths }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::FileDrop(FileDropEvent::Submit { position }),
            cx,
        );
    })
    .unwrap();
    settle(handle, cx);
}

fn note(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<String> {
    view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::Paste { note, .. }) => Some(note.clone()),
        _ => None,
    })
}

/// Pastes `text` into the dialog's field and presses its Import.
fn paste_and_import(
    view: &Entity<ApiWindow>,
    text: &str,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let field = view.read_with(cx, |v, _| v.import_ui.text.entity_id());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", field), cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
    click("paste-import", handle, cx);
}

/// Dropping Postman's export on the dialog is the whole import; what didn't come over
/// stays listed until read. Imported twice, an environment never replaces the first,
/// which may hold this machine's secrets by now; Insomnia's come with its collection.
#[gpui_kit::test]
fn a_postman_file_dropped_on_the_dialog_is_imported(cx: &mut TestAppContext) {
    let (ws, _) = workspace("import-drop", "https://example.test/users");
    let file = ws.root.join("shop.postman_collection.json");
    let shop = r#"{ "info": { "name": "Shop" }, "item": [
        { "name": "list", "request": { "method": "GET", "url": "{{base}}/items" },
          "event": [{ "listen": "test", "script": { "exec": ["pm.response.json()"] } }] },
        { "name": "signed", "request": { "method": "GET", "url": "{{base}}/s",
                                         "auth": { "type": "asap", "asap": [] } } } ] }"#;
    std::fs::write(&file, shop).unwrap();
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-o", handle, cx);
    drop_on_dialog(&file, handle, cx);
    let shop = ws.collections().join("Shop");
    assert_eq!(ws.load_requests_in(&shop, None).unwrap().len(), 2);
    let said = note(&view, cx).expect("the dialog stays to say what didn't come over");
    assert!(said.contains("signed: asap auth"), "{said}");
    assert!(said.contains("Scripts that run when you send: 1"), "{said}");

    let env = r#"{ "name": "Prod", "values": [{ "key": "host", "value": "h" }] }"#;
    for _ in 0..2 {
        paste_and_import(&view, env, handle, cx);
        assert_eq!(note(&view, cx), None, "nothing to report closes it");
        press("secondary-o", handle, cx);
    }
    let envs = view.read_with(cx, |v, _| v.wb.envs.clone());
    assert_eq!(envs, ["Prod", "Prod copy"]);

    let insomnia = "type: collection.insomnia.rest/5.0\nname: Ins\ncollection: []\n\
                    environments:\n  subEnvironments:\n    - name: Prod\n      data: {a: b}\n";
    paste_and_import(&view, insomnia, handle, cx);
    let (envs, status) = view.read_with(cx, |v, _| (v.wb.envs.clone(), v.wb.status.clone()));
    assert_eq!(envs, ["Prod", "Prod copy", "Prod copy 2"]);
    assert!(status.ends_with("and 1 environment"), "{status}");
}

fn native_git(root: &Path) -> PathBuf {
    let dir = root.with_extension("native-git");
    let files = [
        (
            "postman/collections/Orders/List.request.yaml",
            "$kind: http-request\nmethod: GET\nurl: '{{base}}/orders'\n",
        ),
        (
            "postman/environments/Stage.environment.yaml",
            "name: Stage\nvalues:\n  - key: base\n    value: https://stage.test\n",
        ),
        (
            "postman/globals/workspace.globals.yaml",
            "values:\n  - key: team\n    value: red\n",
        ),
    ];
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

/// Postman's Native Git keeps a workspace as folders of YAML; dropping that folder
/// brings its collections, environments and globals at once.
#[gpui_kit::test]
fn a_postman_v3_folder_dropped_on_the_dialog_is_imported(cx: &mut TestAppContext) {
    let (ws, _) = workspace("import-v3", "https://example.test/users");
    let dir = native_git(&ws.root);
    let (handle, view) = open(ws.clone(), cx);
    click("more", handle, cx);
    // Copy as, Export, a separator, then Import….
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(3usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    let offered = cx
        .update_window(handle.into(), |_, window, _| {
            window.try_find("paste-folder").is_some()
        })
        .unwrap();
    assert!(offered, "a folder can be chosen too");
    drop_on_dialog(&dir, handle, cx);
    assert_eq!(note(&view, cx), None, "everything came over");
    let orders = ws.collections().join("Orders");
    assert_eq!(ws.load_requests_in(&orders, None).unwrap().len(), 1);
    let envs = view.read_with(cx, |v, _| v.wb.envs.clone());
    assert!(envs.contains(&"Stage".to_owned()), "{envs:?}");
    let (globals, _) = ws.load_env(None).unwrap();
    assert!(
        globals
            .iter()
            .any(|kv| kv.key == "team" && kv.value == "red")
    );
}

/// Choose file… imports what the file dialog picks; exporting every collection as
/// Postman (the ⋯ menu's Export ▸ Postman collection…) writes where the save dialog says.
#[gpui_kit::test]
fn files_come_in_and_go_out_through_the_system_dialogs(cx: &mut TestAppContext) {
    let (ws, _) = workspace("import-export", "https://example.test/users");
    let file = ws.root.join("pets.postman_collection.json");
    let pets = r#"{ "info": { "name": "Pets" }, "item": [
        { "name": "list", "request": { "method": "GET", "url": "https://pets.test" } } ] }"#;
    std::fs::write(&file, pets).unwrap();
    let (handle, view) = open(ws.clone(), cx);
    press("secondary-o", handle, cx);
    click("paste-file", handle, cx);
    assert!(cx.did_prompt_for_paths());
    let picked = file.clone();
    // The system dialog offers files, not folders: Choose folder… is the other button.
    cx.simulate_path_prompt_response(move |asked| {
        (asked.files && !asked.directories).then(|| vec![picked])
    });
    settle(handle, cx);
    assert_eq!(note(&view, cx), None);
    assert!(ws.exists(&ws.collections().join("Pets")));

    let out = ws.root.with_extension("export.json");
    let root = ws.collections();
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| v.ask_export(root, Format::Postman, window, cx))
    })
    .unwrap();
    let to = out.clone();
    cx.simulate_new_path_selection(move |_| Some(to));
    settle(handle, cx);
    let written = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(written.contains("\"Pets\""), "{written}");
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    assert!(status.starts_with("Saved"), "{status}");
}
