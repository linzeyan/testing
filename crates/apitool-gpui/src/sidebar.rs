use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use apitool_core::i18n::{t, tf};
use apitool_core::store::Node;
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::switcher::filtered;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::tree::{TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::*;

use crate::window::ApiWindow;

fn tree_items(
    nodes: &[Node],
    expanded: &HashSet<SharedString>,
    all: bool,
    methods: &mut HashMap<SharedString, String>,
) -> Vec<TreeItem> {
    (nodes.iter())
        .map(|node| match node {
            Node::Folder {
                name,
                path,
                children,
                ..
            } => {
                let id: SharedString = path.display().to_string().into();
                let open = all || expanded.contains(&id);
                TreeItem::new(id, name.clone())
                    .folder(true)
                    .expanded(open)
                    .children(tree_items(children, expanded, all, methods))
            }
            Node::Request {
                name, path, method, ..
            } => {
                let id: SharedString = path.display().to_string().into();
                methods.insert(id.clone(), method.clone());
                TreeItem::new(id, name.clone())
            }
        })
        .collect()
}

impl ApiWindow {
    /// While filtering, every folder with a match is open.
    pub(crate) fn reload_tree(&mut self, cx: &mut Context<Self>) {
        let query = self.wb.tree_filter.trim().to_lowercase();
        let found;
        let nodes = match query.is_empty() {
            true => &self.wb.tree,
            false => {
                found = filtered(&self.wb.tree, &query);
                &found
            }
        };
        self.methods.clear();
        let items = tree_items(nodes, &self.expanded, !query.is_empty(), &mut self.methods);
        self.tree.update(cx, |tree, cx| tree.set_items(items, cx));
        self.shown_tree = self.wb.tree_changes;
    }

    /// Opens the folders holding `path`, so it's in sight.
    pub(crate) fn reveal(&mut self, path: &Path) {
        let top = self.wb.ws.collections();
        for dir in path.ancestors().skip(1) {
            if !dir.starts_with(&top) || dir == top {
                break;
            }
            self.expanded.insert(dir.display().to_string().into());
        }
    }

    pub(crate) fn tree_event(
        &mut self,
        _: Entity<TreeState>,
        event: &TreeEvent,
        _: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => drop(self.expanded.insert(id.clone())),
            TreeEvent::Collapsed(id) => drop(self.expanded.remove(id)),
        }
    }

    pub(crate) fn filter_event(
        &mut self,
        filter: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::Change = event {
            self.wb.tree_filter = filter.read(cx).value().to_string();
            self.reload_tree(cx);
            cx.notify();
        }
    }

    fn ask_name(&mut self, kind: NameKind, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.dialog = Some(Dialog::name(kind, ""));
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let methods = self.methods.clone();
        let open = self.wb.open.as_ref().map(|o| o.path.display().to_string());
        let new_key = match cx.platform_info().is_mac() {
            true => "⌘N",
            false => "Ctrl+N",
        };
        let tools = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_2()
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.filter).small().cleanable(true)),
            )
            .child(
                Button::new("new-request")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::FilePlus))
                    .tooltip(tf("New request ({})", &[&new_key]))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.new_request();
                        this.sync(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("new-collection")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::LayersPlus))
                    .tooltip(t(
                        "New collection: requests with their own variables, auth and scripts",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let top = this.wb.ws.collections();
                        this.ask_name(NameKind::NewFolder(top), window, cx);
                    })),
            )
            .child(self.more_menu(cx));
        div()
            .id("sidebar")
            .w(px(260.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(tools)
            .child(
                div()
                    .flex_1()
                    .child(tree(&self.tree, move |ix, entry, _, _, _| {
                        let item = entry.item();
                        let id = item.id.clone();
                        let mark = match (entry.is_folder(), entry.is_expanded()) {
                            (true, true) => "▾",
                            (true, false) => "▸",
                            _ => "",
                        };
                        let row = div().flex().items_center().gap_1().text_sm();
                        let row = match methods.get(&id) {
                            Some(method) => row.child(ApiWindow::method_label(method)),
                            None => row.child(div().w(px(12.)).child(mark)),
                        };
                        let this = this.clone();
                        let request = methods.contains_key(&id);
                        ListItem::new(("row", ix))
                            .selected(open.as_deref() == Some(id.as_ref()))
                            .pl(px(8. + 14. * entry.depth() as f32))
                            .py(px(2.))
                            .child(row.child(item.label.clone()))
                            .on_click(move |_, window, cx| {
                                if request {
                                    let path = PathBuf::from(id.as_ref());
                                    let _ = this.update(cx, |this, cx| this.open(path, window, cx));
                                }
                            })
                    })),
            )
    }
}
