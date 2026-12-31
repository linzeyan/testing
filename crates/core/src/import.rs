//! The one Import box: what was pasted, dropped or pointed to is recognised by its
//! shape, so nobody has to know which menu item their file belongs to.

use serde_json::Value;

pub use crate::postman::Import;

/// JSON, else YAML (OpenAPI specs mostly are).
pub fn value(text: &str) -> Result<Value, String> {
    match serde_json::from_str(text) {
        Ok(v) => Ok(v),
        Err(json) if text.trim_start().starts_with(['{', '[']) => Err(format!("not JSON: {json}")),
        Err(_) => serde_yaml_ng::from_str(text).map_err(|e| format!("not JSON or YAML: {e}")),
    }
}

pub fn parse(text: &str) -> Result<Import, String> {
    let v = value(text)?;
    if crate::openapi::is_spec(&v) {
        return Ok(crate::openapi::import(&v));
    }
    if crate::insomnia::is_insomnia(&v) {
        return Ok(crate::insomnia::import(&v));
    }
    if crate::har::is_har(&v) {
        return Ok(crate::har::import(&v));
    }
    if crate::postman3::is_v3(&v) {
        return crate::postman3::import(&v);
    }
    crate::postman::from_value(&v).map_err(|_| {
        "not something apitool imports: a Postman collection (v2.1 or v3), environment or \
         globals, an Insomnia export, an OpenAPI/Swagger spec or a HAR file"
            .to_owned()
    })
}

/// What an import added to the workspace.
#[derive(Default)]
pub struct Imported {
    /// The new top-level folders, as shown in the tree.
    pub folders: Vec<String>,
    pub requests: usize,
    /// The names given, which differ from the file's when one was taken.
    pub environments: Vec<String>,
    /// How many globals were added.
    pub globals: usize,
    /// What didn't come over as it was.
    pub warnings: Vec<String>,
    /// Scripts that run with its requests, their folders' included, and the files of this
    /// computer its requests name: a list of requests shows neither.
    pub scripts: usize,
    pub files: usize,
}

/// `text` is the JSON or YAML. Nothing already there is replaced: a taken folder or
/// environment name gets " copy".
pub fn into_workspace(ws: &crate::store::Workspace, text: &str) -> Result<Imported, String> {
    add(ws, vec![parse(text)?], Vec::new())
}

/// A file, or a folder of Postman v3 YAML: one collection, or a Native Git workspace with
/// its environments and globals.
pub fn path_into_workspace(
    ws: &crate::store::Workspace,
    path: &std::path::Path,
) -> Result<Imported, String> {
    if path.is_dir() {
        let (imports, warnings) = crate::postman3::read_dir(path)?;
        return add(ws, imports, warnings);
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    into_workspace(ws, &text)
}

fn add(
    ws: &crate::store::Workspace,
    imports: Vec<Import>,
    warnings: Vec<String>,
) -> Result<Imported, String> {
    let mut done = Imported {
        warnings,
        ..Default::default()
    };
    for import in imports {
        match import {
            Import::Collection {
                name,
                folders,
                requests,
                warnings,
                environments,
            } => {
                let dir = ws.add_tree(&name, &folders, &requests)?;
                done.folders.push(ws.display_name(&dir));
                done.requests += requests.len();
                let of_folders =
                    (folders.iter()).flat_map(|(_, f)| [&f.scope.pre_request, &f.scope.tests]);
                let of_requests = requests
                    .iter()
                    .flat_map(|(_, r)| [&r.pre_request, &r.tests]);
                done.scripts += (of_folders.chain(of_requests))
                    .filter(|script| !script.trim().is_empty())
                    .count();
                done.files += (requests.iter())
                    .map(|(_, r)| crate::uploads::named(r))
                    .sum::<usize>();
                for (env, shared, secret) in &environments {
                    done.environments.push(ws.add_env(env, shared, secret)?);
                }
                done.warnings.extend(warnings);
            }
            Import::Environment {
                name,
                shared,
                secret,
            } => done.environments.push(ws.add_env(&name, &shared, &secret)?),
            Import::Globals { shared, secret } => {
                let (mut own, mut own_secret) = ws.load_env(None)?;
                for (kv, is_secret) in (shared.into_iter().map(|kv| (kv, false)))
                    .chain(secret.into_iter().map(|kv| (kv, true)))
                {
                    if own.iter().chain(&own_secret).any(|o| o.key == kv.key) {
                        let what = format!("globals: {} is already set; kept as it was", kv.key);
                        done.warnings.push(what);
                        continue;
                    }
                    match is_secret {
                        true => own_secret.push(kv),
                        false => own.push(kv),
                    }
                    done.globals += 1;
                }
                ws.save_env(None, &own, &own_secret)?;
            }
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Workspace;
    use crate::workbench::Workbench;
    use crate::workbench::dialogs::Dialog;

    fn workbench(name: &str) -> Workbench<(), ()> {
        let dir = std::env::temp_dir().join(format!("apitool-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir).unwrap();
        Workbench::new(ws, crate::update::Edition::Egui)
    }

    /// The collection's script, its folder's and a request's, and one of blank lines only.
    const POSTMAN: &str = r#"{ "info": { "name": "Shop" },
        "event": [{ "listen": "prerequest", "script": { "exec": ["pm.sendRequest('http://x')"] } }],
        "item": [{ "name": "Admin",
            "event": [{ "listen": "test", "script": { "exec": ["pm.test('a', () => {})"] } }],
            "item": [{ "name": "add",
                "event": [{ "listen": "test", "script": { "exec": ["console.log(1)"] } },
                          { "listen": "prerequest", "script": { "exec": ["", "  "] } }],
                "request": { "method": "POST", "url": "http://h.test/", "body": { "mode": "formdata",
                    "formdata": [{ "key": "f", "type": "file", "src": "/etc/hosts" },
                                 { "key": "off", "type": "file", "src": "/etc/passwd", "disabled": true },
                                 { "key": "none", "type": "file", "src": "" },
                                 { "key": "text", "value": "plain" }] } } },
              { "name": "put", "request": { "method": "PUT", "url": "http://h.test/",
                    "body": { "mode": "file", "file": { "src": "/etc/group" } } } }] }] }"#;

    /// An import can bring scripts, a folder's too, and paths to files here, and the tree it
    /// ends up in shows neither.
    #[test]
    fn an_import_counts_its_scripts_and_the_files_it_names() {
        let wb = workbench("import-counts");
        let insomnia = r#"
type: collection.insomnia.rest/5.0
name: Ins
collection:
  - name: Users
    scripts:
      preRequest: insomnia.environment.set("a", 1)
    children:
      - name: add
        url: http://h.test/
        method: POST
        body: { mimeType: application/octet-stream, fileName: /etc/hosts }
        scripts:
          afterResponse: insomnia.test("ok", () => {})
"#;
        let har = r#"{ "log": { "entries": [{ "request": { "method": "POST",
            "url": "http://h.test/", "headers": [], "postData": {
                "mimeType": "multipart/form-data",
                "params": [{ "name": "f", "fileName": "photo.png" }] } } }] } }"#;
        let spec = r#"{ "openapi": "3.0.0", "info": { "title": "Pets", "version": "1" },
            "paths": { "/pets": { "get": {} } } }"#;
        for (text, scripts, files) in [(POSTMAN, 3, 3), (insomnia, 2, 1), (har, 0, 1), (spec, 0, 0)]
        {
            let i = into_workspace(&wb.ws, text).unwrap();
            assert!(i.requests > 0);
            assert_eq!((i.scripts, i.files), (scripts, files), "{text}");
        }
        let _ = std::fs::remove_dir_all(&wb.ws.root);
    }

    /// The dialog stays to say it, before anything is sent; with nothing to say it closes.
    #[test]
    fn the_import_dialog_says_what_came_along() {
        let mut wb = workbench("import-says");
        let mut import = |text: &str| {
            wb.dialog = Some(Dialog::Paste {
                text: text.into(),
                note: String::new(),
            });
            wb.submit_import(text);
            match wb.dialog.take() {
                Some(Dialog::Paste { note, .. }) => Some(note),
                _ => None,
            }
        };
        assert_eq!(
            import(POSTMAN).unwrap(),
            "Imported 2 requests into \"Shop\"\n\
             Look these over before you send:\n\
             • Scripts that run when you send: 3\n\
             • Paths to files on this computer: 3\n\
             Not carried over as it was:\n\
             • Admin/add: file part \"none\" has no file"
        );
        let plain = r#"{ "info": { "name": "P" }, "item": [
            { "name": "get", "request": { "url": "http://h.test/" } }] }"#;
        assert_eq!(import(plain), None);

        let mut draft = crate::model::Request::default();
        for (args, said) in [
            (
                "-F f=@/etc/hosts -F t=x",
                "Imported curl command; paths to files on this computer: 1",
            ),
            ("-d a=b", "Imported curl command"),
        ] {
            draft.url = format!("curl http://h.test/ {args}");
            let status = crate::workbench::editor::url_edited(&mut draft);
            assert_eq!(status, Some(Ok(said.into())));
        }
        let _ = std::fs::remove_dir_all(&wb.ws.root);
    }
}
