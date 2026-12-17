use std::path::{Path, PathBuf};

use apitool_core::i18n::{t, tf};
use apitool_core::model::SortBy;
use apitool_core::store::Node;
use apitool_core::workbench::dialogs::{Dialog, NameKind, TreeAction};
use apitool_core::workbench::editor::Format;
use apitool_core::workbench::sidebar::TabMenu;
use apitool_core::workbench::tabs::FolderTab;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::window::ApiWindow;

/// A menu item doing `action` to the window; `action` makes it anew for each click.
fn item(
    this: &WeakEntity<ApiWindow>,
    label: impl Into<SharedString>,
    icon: Option<Lucide>,
    action: impl Fn() -> TreeAction + 'static,
) -> PopupMenuItem {
    let this = this.clone();
    let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let action = action();
        let _ = this.update(cx, |this, cx| this.tree_act(action, window, cx));
    });
    match icon {
        Some(icon) => item.icon(Icon::new(icon)),
        None => item,
    }
}

/// How the folder at `path` lists its requests.
fn sort_of(nodes: &[Node], path: &Path) -> Option<(SortBy, bool)> {
    nodes.iter().find_map(|node| match node {
        Node::Folder { path: p, sort, .. } if p == path => Some(*sort),
        Node::Folder { children, .. } => sort_of(children, path),
        Node::Request { .. } => None,
    })
}

/// A tree row's menu, from right-clicking it or its `⋯`: the picked rows' when it's one
/// of several picked, else the row's own.
pub(crate) fn row_menu(
    this: &WeakEntity<ApiWindow>,
    id: &SharedString,
    folder: bool,
    menu: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(view) = this.upgrade() else {
        return menu;
    };
    let path = PathBuf::from(id.as_ref());
    let (picked, name, sort, collection) = {
        let wb = &view.read(cx).wb;
        let sort = sort_of(&wb.tree, &path).unwrap_or_default();
        let collection = path.parent() == Some(wb.ws.collections().as_path());
        (wb.tree_picked.clone(), wb.name_of(&path), sort, collection)
    };
    if picked.len() >= 2 && picked.contains(&path) {
        let label = tf("Delete {} items", &[&picked.len()]);
        return menu.item(item(this, label, Some(Lucide::Trash), move || {
            TreeAction::Dialog(Dialog::Delete(picked.clone()))
        }));
    }
    // Shows the keys beside Rename and Delete, which act on the row the tree is at.
    let menu = menu.action_context(view.read(cx).focus.clone());
    let p = path.clone();
    let rename = item(this, t("Rename"), Some(Lucide::Pencil), move || {
        TreeAction::Dialog(Dialog::name(NameKind::Rename(p.clone()), name.clone()))
    })
    .action(Box::new(crate::window::Rename));
    let p = path.clone();
    let duplicate = item(this, t("Duplicate"), Some(Lucide::CopyPlus), move || {
        TreeAction::Duplicate(p.clone())
    });
    let p = path.clone();
    let delete = item(this, t("Delete"), Some(Lucide::Trash), move || {
        TreeAction::Dialog(Dialog::Delete(vec![p.clone()]))
    })
    .action(Box::new(crate::window::DeleteRows));
    if !folder {
        let p = path.clone();
        return menu
            .item(item(
                this,
                t("Open in new tab"),
                Some(Lucide::ExternalLink),
                move || TreeAction::OpenNew(p.clone()),
            ))
            .separator()
            .item(rename)
            .item(duplicate)
            .item(delete);
    }
    let p = path.clone();
    let run = match collection {
        true => t("Run collection"),
        false => t("Run folder"),
    };
    let run = item(this, run, Some(Lucide::Play), move || {
        TreeAction::Run(p.clone())
    });
    let p = path.clone();
    let settings = match collection {
        true => t("Collection settings…"),
        false => t("Folder settings…"),
    };
    let settings = item(this, settings, Some(Lucide::Settings), move || {
        TreeAction::FolderSettings(p.clone())
    });
    let p = path.clone();
    let mock = item(
        this,
        t("Start mock server"),
        Some(Lucide::Server),
        move || TreeAction::Mock(p.clone()),
    );
    let p = path.clone();
    let new_request = item(this, t("New request"), Some(Lucide::FilePlus), move || {
        TreeAction::Dialog(Dialog::name(NameKind::NewRequest(p.clone()), ""))
    });
    let p = path.clone();
    let new_folder = item(this, t("New folder"), Some(Lucide::FolderPlus), move || {
        TreeAction::Dialog(Dialog::name(NameKind::NewFolder(p.clone()), ""))
    });
    let (sorting, copying, exporting) = (
        (this.clone(), path.clone()),
        (this.clone(), path.clone()),
        (this.clone(), path.clone()),
    );
    menu.item(run)
        .separator()
        .item(new_request)
        .item(new_folder)
        .item(rename)
        .item(duplicate)
        .item(delete)
        .separator()
        .submenu_with_icon(
            Some(Icon::new(Lucide::ArrowUpDown)),
            t("Sort requests"),
            window,
            cx,
            move |menu, _, _| sort_menu(&sorting.0, &sorting.1, sort, menu),
        )
        .item(settings)
        .submenu_with_icon(
            Some(Icon::new(Lucide::Copy)),
            t("Copy as"),
            window,
            cx,
            move |menu, _, _| {
                Format::ALL.into_iter().fold(menu, |menu, format| {
                    let dir = copying.1.clone();
                    menu.item(item(&copying.0, format.name(), None, move || {
                        TreeAction::Copy(dir.clone(), format)
                    }))
                })
            },
        )
        .submenu_with_icon(
            Some(Icon::new(Lucide::Upload)),
            t("Export"),
            window,
            cx,
            move |menu, _, _| {
                Format::ALL.into_iter().fold(menu, |menu, format| {
                    let dir = exporting.1.clone();
                    let label = format!("{}…", format.name());
                    menu.item(item(&exporting.0, label, None, move || {
                        TreeAction::Export(dir.clone(), format)
                    }))
                })
            },
        )
        .item(mock)
}

/// How a folder lists its requests: by hand (None), or by when made, last changed, name or
/// kind, either way. Its subfolders keep theirs.
fn sort_menu(
    this: &WeakEntity<ApiWindow>,
    dir: &Path,
    (by, descending): (SortBy, bool),
    menu: PopupMenu,
) -> PopupMenu {
    let pick = |menu: PopupMenu, to: (SortBy, bool), label: &str, enabled: bool| {
        let dir = dir.to_owned();
        menu.item(
            item(this, label.to_owned(), None, move || {
                TreeAction::Sort(dir.clone(), to.0, to.1)
            })
            .checked((by, descending) == to)
            .disabled(!enabled),
        )
    };
    let menu = pick(menu, (SortBy::None, false), t("None (as arranged)"), true);
    let menu = [
        (SortBy::Created, t("Date created")),
        (SortBy::Updated, t("Date modified")),
        (SortBy::Name, t("Name")),
        (SortBy::Type, t("Type (HTTP, GraphQL, WebSocket…)")),
        (SortBy::Method, t("Method (GET, POST…)")),
    ]
    .into_iter()
    .fold(menu, |menu, (to, label)| {
        let way = if by == to { descending } else { false };
        pick(menu, (to, way), label, true)
    });
    let sorted = by != SortBy::None;
    let menu = pick(menu.separator(), (by, false), t("Ascending"), sorted);
    pick(menu, (by, true), t("Descending"), sorted)
}

/// A tab's menu, for tab `ix`.
pub(crate) fn tab_menu(
    this: &WeakEntity<ApiWindow>,
    ix: usize,
    menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let Some(view) = this.upgrade() else {
        return menu;
    };
    let wb = &view.read(cx).wb;
    let Some(path) = wb.tabs.get(ix).map(|t| t.path.clone()) else {
        return menu;
    };
    let reopen = !wb.closed.is_empty();
    let pick = |label: &str, icon: Option<Lucide>, what: TabMenu| {
        let this = this.clone();
        let item = PopupMenuItem::new(label.to_owned()).on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.wb.tab_menu(ix, what);
                this.sync(window, cx);
                cx.notify();
            });
        });
        match icon {
            Some(icon) => item.icon(Icon::new(icon)),
            None => item,
        }
    };
    let close = {
        let (this, path) = (this.clone(), path.clone());
        PopupMenuItem::new(t("Close tab"))
            .icon(Icon::new(Lucide::X))
            .on_click(move |_, window, cx| {
                let path = path.clone();
                let _ = this.update(cx, |this, cx| this.close_tab(path, window, cx));
            })
    };
    let reveal = {
        let this = this.clone();
        PopupMenuItem::new(t("Reveal in sidebar"))
            .icon(Icon::new(Lucide::PanelLeft))
            .on_click(move |_, window, cx| {
                let path = path.clone();
                let _ = this.update(cx, |this, cx| this.reveal_row(&path, window, cx));
            })
    };
    menu.item(pick(
        t("Duplicate request"),
        Some(Lucide::CopyPlus),
        TabMenu::Duplicate,
    ))
    .item(reveal)
    .separator()
    .item(close)
    .item(pick(t("Close other tabs"), None, TabMenu::Others))
    .item(pick(t("Close tabs to the right"), None, TabMenu::Right))
    .item(pick(t("Close all tabs"), None, TabMenu::All))
    .separator()
    .item(pick(t("Reopen closed tab"), Some(Lucide::Undo2), TabMenu::Reopen).disabled(!reopen))
}

impl ApiWindow {
    /// Does what a tree row's menu picked.
    pub(crate) fn tree_act(
        &mut self,
        action: TreeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TreeAction::OpenNew(path) => self.wb.open_new(path),
            TreeAction::Dialog(dialog) => self.wb.dialog = Some(dialog),
            TreeAction::Duplicate(path) => self.wb.duplicate(&path),
            TreeAction::Copy(dir, format) => self.copy_as(&dir, format, cx),
            TreeAction::Export(dir, format) => self.ask_export(dir, format, window, cx),
            TreeAction::Sort(dir, by, descending) => self.wb.sort_folder(&dir, by, descending),
            TreeAction::Run(dir) => self.wb.open_runner(dir),
            TreeAction::FolderSettings(dir) => {
                self.wb.open_folder_editor(dir.clone());
                if let Some(ed) = self.wb.folders.get_mut(self.wb.folder_at)
                    && ed.dir == dir
                {
                    ed.tab = FolderTab::Vars;
                }
            }
            TreeAction::Mock(dir) => self.wb.start_mock(dir, &self.repaint.clone()),
            _ => {}
        }
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn copy_as(&mut self, dir: &Path, format: Format, cx: &mut Context<Self>) {
        if let Some(text) = self.wb.copy_as(dir, format) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// Export asks where, in the system's save dialog, then writes there.
    pub(crate) fn ask_export(
        &mut self,
        dir: PathBuf,
        format: Format,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (file, _) = self.wb.export_file(&dir, format);
        let to = cx.prompt_for_new_path(&self.wb.downloads(), Some(&file));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(to))) = to.await {
                let _ = this.update(cx, |this, cx| this.export_to(&dir, format, &to, cx));
            }
        })
        .detach();
    }

    /// What Export does once the save dialog gave it a file.
    pub fn export_to(&mut self, dir: &Path, format: Format, to: &Path, cx: &mut Context<Self>) {
        self.wb.export(dir, format, to);
        cx.notify();
    }
}
