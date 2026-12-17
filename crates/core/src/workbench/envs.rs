//! Environments, the globals and the variables they hold, as both editions show them.

use std::collections::HashMap;

use crate::i18n::{n_, t, tf};
use crate::model::Request;
use crate::workbench::dialogs::{Dialog, EnvEditor, FolderEditor, NameKind};
use crate::workbench::palette::{self, Rgb};
use crate::workbench::{Repaint, Workbench};

/// What an environment can be painted, so prod is hard to miss.
pub const ENV_COLORS: [(&str, Rgb); 5] = [
    (n_("Red"), palette::RED),
    (n_("Orange"), palette::ORANGE),
    (n_("Green"), [80, 180, 100]),
    (n_("Blue"), [70, 130, 220]),
    (n_("Purple"), [160, 100, 220]),
];

/// A row of the Variables panel.
pub struct ScopeVar {
    pub name: String,
    pub value: String,
    /// The nearer scope whose value wins over this one.
    pub over: Option<String>,
    pub secret: bool,
}

/// Every variable `{{name}}` can resolve to right now, nearest scope first, each sorted.
pub struct InScope {
    pub folders: Vec<(String, String)>,
    /// The active environment's name and variables.
    pub env: Option<(String, Vec<ScopeVar>)>,
    pub globals: Vec<ScopeVar>,
}

/// The `{{names}}` in `draft` that nothing defines: not asked for on Send (`{{?name}}`),
/// and none while a pre-request script could set them.
pub fn undefined(draft: &Request, vars: &HashMap<String, String>) -> Vec<String> {
    let scripted = !draft.pre_request.trim().is_empty() || !draft.inherited.pre_request.is_empty();
    if scripted {
        return Vec::new();
    }
    let (_, mut missing) = draft.resolved(vars);
    missing.retain(|n| !n.starts_with('?'));
    missing
}

impl EnvEditor {
    /// What `{{…}}` is in this environment, not in the active one: a value made of another
    /// variable is undefined only when that one is nowhere.
    pub fn vars(&self, globals: &HashMap<String, String>) -> HashMap<String, String> {
        let mut vars = globals.clone();
        let own = (self.shared.iter().chain(&self.secret)).filter(|v| v.enabled);
        vars.extend(own.map(|v| (v.key.clone(), v.value.clone())));
        vars
    }
}

impl FolderEditor {
    /// What `{{…}}` is on the folder's page: its own variables over those of the folders
    /// above, the active environment's and the globals.
    pub fn vars(
        &self,
        globals: &HashMap<String, String>,
        env: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut vars = globals.clone();
        vars.extend(env.clone());
        vars.extend(self.parent.vars.clone());
        let own = self.folder.vars.iter().filter(|v| v.enabled);
        vars.extend(own.map(|v| (v.key.clone(), v.value.clone())));
        vars
    }
}

impl<I, U> Workbench<I, U> {
    pub fn env_rgb(&self) -> Option<Rgb> {
        let env = self.active_env.as_ref()?;
        self.env_colors.get(env).copied()
    }

    /// Paints the active environment, or (`None`) takes its colour off.
    pub fn set_env_color(&mut self, rgb: Option<Rgb>) {
        let Some(env) = self.active_env.clone() else {
            return;
        };
        match rgb {
            Some(rgb) => drop(self.env_colors.insert(env, rgb)),
            None => drop(self.env_colors.remove(&env)),
        }
        self.save_state();
    }

    /// Where a field's right-click menu can store a selection: the active environment, if
    /// any, then the globals (`None`), each with its variable names. None under the
    /// environment editor: its Save writes back what it loaded, over a value set meanwhile.
    pub fn var_scopes(&self) -> Vec<(Option<String>, Vec<String>)> {
        if self.env_editor.is_some() {
            return Vec::new();
        }
        let names = |vars: &HashMap<String, String>| {
            let mut names: Vec<String> = vars.keys().cloned().collect();
            names.sort_by_key(|n| n.to_lowercase());
            names
        };
        let env = (self.active_env.clone()).map(|e| (Some(e), names(&self.vars)));
        env.into_iter()
            .chain([(None, names(&self.globals))])
            .collect()
    }

    /// A selection stored from a right-click menu: under a name picked from the scope's,
    /// on its side, or (`None`) under one the name dialog asks for.
    pub fn set_picked(&mut self, env: Option<String>, name: Option<String>, value: String) {
        match name {
            Some(name) => {
                if let Err(e) = self.set_var(env.as_deref(), &name, &value, true) {
                    self.fail(e);
                }
            }
            // Secret unless unticked: selections are often tokens, which mustn't reach git
            // unasked.
            None => {
                let kind = NameKind::NewVar {
                    env,
                    value,
                    secret: true,
                };
                self.dialog = Some(Dialog::name(kind, ""));
            }
        }
    }

    /// The prompt dialog's Send: its answers go to this send only, and are offered again.
    pub fn answer_prompt(&mut self, repaint: &Repaint) {
        let Some(Dialog::Prompt { values, download }) = self.dialog.take() else {
            return;
        };
        self.prompted.extend(values.iter().cloned());
        self.answers = Some(values.into_iter().collect());
        self.send(repaint, download);
    }

    pub fn in_scope(&self) -> InScope {
        let folder =
            (self.open.as_ref()).map_or_else(HashMap::new, |o| o.draft.inherited.vars.clone());
        let sorted = |vars: &HashMap<String, String>| {
            let mut vars: Vec<(String, String)> =
                vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            vars.sort_by_key(|(k, _)| k.to_lowercase());
            vars
        };
        let row = |(name, value): (String, String), over: Option<&str>| ScopeVar {
            secret: self.secrets.contains(&name),
            over: over.map(str::to_owned),
            name,
            value,
        };
        let env = self.active_env.clone().map(|name| {
            let rows = sorted(&self.vars).into_iter().map(|kv| {
                let over = folder.contains_key(&kv.0).then_some(t("Folders"));
                row(kv, over)
            });
            (name, rows.collect())
        });
        let env_name = self.active_env.clone().unwrap_or_default();
        let globals = sorted(&self.globals).into_iter().map(|kv| {
            let over = if folder.contains_key(&kv.0) {
                Some(t("Folders"))
            } else if self.vars.contains_key(&kv.0) {
                Some(env_name.as_str())
            } else {
                None
            };
            row(kv, over)
        });
        InScope {
            folders: sorted(&folder),
            env,
            globals: globals.collect(),
        }
    }

    /// The editor's Close: a first click with edits only asks, turning it Discard changes.
    pub fn close_env_editor(&mut self) {
        let Some(ed) = &mut self.env_editor else {
            return;
        };
        if ed.dirty() && !ed.confirm_discard {
            ed.confirm_discard = true;
        } else {
            self.env_editor = None;
        }
    }

    /// Saves the editor, then asks for the name of a copy of it (e.g. dev → prod).
    pub fn duplicate_env(&mut self) {
        let from = self.env_editor.as_ref().and_then(|ed| ed.env.clone());
        if self.save_env_editor()
            && let Some(from) = from
        {
            let name = format!("{from} copy");
            self.dialog = Some(Dialog::name(NameKind::DuplicateEnv(from), name));
        }
    }

    /// The edited environment as Postman's Import > Raw text takes it, edits included.
    pub fn env_postman(&mut self) -> Option<String> {
        let ed = self.env_editor.as_ref()?;
        let name = ed.env.as_deref()?;
        let json = crate::postman::environment_json(name, &ed.shared, &ed.secret);
        self.status = tf("Copied {} as a Postman environment", &[&name]);
        Some(json)
    }
}
