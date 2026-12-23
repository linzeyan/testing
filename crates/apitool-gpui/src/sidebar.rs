use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use apitool_core::i18n::{t, tf};
use apitool_core::store::Node;
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::palette::status_rgb;
use apitool_core::workbench::sidebar::{DropAt, TreeRow, can_drop, drop_at};
use apitool_core::workbench::switcher::filtered;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::tree::{TreeEvent, TreeItem, TreeState, tree};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::tree_menu::row_menu;
use crate::window::ApiWindow;

/// What a drag in the tree holds: these rows, in the tree's order.
pub(crate) struct Held(pub Rc<Vec<PathBuf>>);

/// What follows the pointer while rows are dragged.
struct HeldLabel(SharedString);

impl Render for HeldLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .text_sm()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .child(self.0.clone())
    }
}

/// Near the tree's top or bottom edge, a drag scrolls it that way, faster the closer.
const EDGE: f32 = 32.0;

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

    /// The tab menu's "Reveal in sidebar": `path`'s row in sight, the filter cleared if it
    /// hides it.
    pub(crate) fn reveal_row(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wb.tree_filter.is_empty() {
            self.clear_filter(window, cx);
        }
        self.wb.hide_sidebar = false;
        self.reveal(path);
        self.reload_tree(cx);
        let id: SharedString = path.display().to_string().into();
        self.tree.update(cx, |tree, cx| {
            tree.reveal_item(&id, ScrollStrategy::Center, cx);
            cx.notify();
        });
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

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |f, cx| f.set_value("", window, cx));
        self.wb.tree_filter.clear();
        self.reload_tree(cx);
        cx.notify();
    }

    fn ask_name(&mut self, kind: NameKind, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.dialog = Some(Dialog::name(kind, ""));
        self.sync(window, cx);
        cx.notify();
    }

    /// The rows as laid out in the last frame, top to bottom, and the tree's visible area.
    pub(crate) fn tree_rows(&self, cx: &App) -> (Vec<TreeRow>, Bounds<Pixels>) {
        let tree = self.tree.read(cx);
        let handle = tree.scroll_handle().0.borrow();
        let list = handle.base_handle.bounds();
        let top = list.top() + handle.base_handle.offset().y;
        let count = (0..)
            .take_while(|ix| tree.entry(*ix).is_some())
            .count()
            .max(1);
        let height = (handle.last_item_size).map_or(px(0.), |s| s.contents.height / count as f32);
        let rows = (0..)
            .map_while(|ix| tree.entry(ix).map(|e| (ix, e)))
            .map(|(ix, entry)| {
                let row_top = f32::from(top + height * ix as f32);
                TreeRow {
                    path: PathBuf::from(entry.item().id.as_ref()),
                    top: row_top,
                    bottom: row_top + f32::from(height),
                    folder: entry.is_folder().then(|| entry.is_expanded()),
                }
            })
            .collect();
        (rows, list)
    }

    /// Where what's held would land with the pointer at `at`, if it can.
    fn drop_target(&self, held: &[PathBuf], at: Point<Pixels>, cx: &App) -> Option<DropAt> {
        let (rows, list) = self.tree_rows(cx);
        if !list.contains(&at) {
            return None;
        }
        let root = self.wb.ws.collections();
        drop_at(&rows, f32::from(at.y), 0.0, &root).filter(|to| can_drop(held, to, &root))
    }

    fn drag_over(&mut self, event: &DragMoveEvent<Held>, _: &mut Window, cx: &mut Context<Self>) {
        let at = event.event.position;
        let held = &event.drag(cx).0;
        let hint = self.drop_target(held, at, cx);
        if hint != self.drop_hint {
            self.drop_hint = hint;
            cx.notify();
        }
        let (_, list) = self.tree_rows(cx);
        let (y, top, bottom) = (
            f32::from(at.y),
            f32::from(list.top()),
            f32::from(list.bottom()),
        );
        self.edge = match list.left() <= at.x && at.x <= list.right() {
            true => (top + EDGE - y).max(0.0) - (y - bottom + EDGE).max(0.0),
            false => 0.0,
        };
        if self.edge != 0.0 && !self.edge_running {
            self.edge_running = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let more = this.update(cx, |this, cx| this.edge_scroll(cx));
                    if !more.unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// One step of the scroll a drag held near an edge makes; false once it's over.
    fn edge_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        if !cx.has_active_drag() {
            self.edge = 0.0;
        }
        if self.edge == 0.0 {
            self.edge_running = false;
            return false;
        }
        let handle = self
            .tree
            .read(cx)
            .scroll_handle()
            .0
            .borrow()
            .base_handle
            .clone();
        let (offset, most) = (handle.offset(), handle.max_offset());
        let step = px(self.edge.clamp(-EDGE, EDGE) / 2.0);
        let y = (offset.y + step).clamp(-most.y, px(0.));
        handle.set_offset(point(offset.x, y));
        self.tree.update(cx, |_, cx| cx.notify());
        cx.notify();
        true
    }

    fn drop_held(&mut self, held: &Held, window: &mut Window, cx: &mut Context<Self>) {
        (self.drop_hint, self.edge) = (None, 0.0);
        let Some(at) = self.drop_target(&held.0, window.mouse_position(), cx) else {
            return;
        };
        self.wb.drop_held(held.0.to_vec(), at);
        self.sync(window, cx);
        cx.notify();
    }

    /// A click on a row: Ctrl or Cmd picks it, Shift picks up to it, else a folder opens
    /// or closes and a request opens (pinned on a double click).
    fn row_click(
        &mut self,
        path: PathBuf,
        folder: bool,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.wb.tree_focus = true;
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            self.wb.pick(path);
        } else if modifiers.shift && !folder {
            let (rows, _) = self.tree_rows(cx);
            self.wb.pick_to(path, &rows);
        } else if folder {
            let id: SharedString = path.display().to_string().into();
            if !self.expanded.remove(&id) {
                self.expanded.insert(id);
            }
            self.wb.tree_folder = Some(path);
            self.reload_tree(cx);
        } else {
            self.wb.tree_picked.clear();
            self.wb.activate(path, event.click_count() >= 2);
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn sidebar_tools(&self, cx: &mut Context<Self>) -> Div {
        let new_key = match cx.platform_info().is_mac() {
            true => "⌘N",
            false => "Ctrl+N",
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_2()
            .child(
                div()
                    .id("tree-filter")
                    .flex_1()
                    // Escape leaves the box, and clears it like a search field.
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.clear_filter(window, cx);
                            window.focus(&this.focus, cx);
                            cx.stop_propagation();
                        }
                    }))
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
            // Out in the open: in the ⋯ menu only, a first-time user never found it.
            .child(
                Button::new("import")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::Import))
                    .tooltip(tf(
                        "Import: Postman, OpenAPI, Insomnia, HAR ({})",
                        &[&crate::chrome::key_of(&crate::window::ImportAny, cx)],
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.open_import(window, cx))),
            )
            .child(self.more_menu(cx))
    }

    pub(crate) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let any_picked = !self.wb.tree_picked.is_empty();
        let picks = Rc::new(match any_picked {
            true => self.wb.held_picks(&self.tree_rows(cx).0),
            false => Vec::new(),
        });
        // The open request is lit while nothing is picked and no folder is clicked.
        let lit: HashSet<SharedString> = match self.wb.tree_picked.is_empty() {
            true => (self.wb.tree_folder.as_ref())
                .or(self.wb.open.as_ref().map(|o| &o.path))
                .map(|p| p.display().to_string().into())
                .into_iter()
                .collect(),
            false => (self.wb.tree_picked.iter())
                .map(|p| p.display().to_string().into())
                .collect(),
        };
        let dragging = cx.has_active_drag();
        let hint = self.drop_hint.clone().filter(|_| dragging);
        let into_root = hint == Some(DropAt::Into(self.wb.ws.collections()));
        let (hovered, more_open) = (self.hovered.clone(), self.more_open.clone());
        let accent = cx.theme().ring;
        let lit_bg = cx.theme().list_active;
        let rows = tree(&self.tree, move |ix, entry, _, _, cx| {
            let item = entry.item();
            let id = item.id.clone();
            let path = PathBuf::from(id.as_ref());
            let folder = entry.is_folder();
            let mark = match (folder, entry.is_expanded()) {
                (true, true) => "▾",
                (true, false) => "▸",
                _ => "",
            };
            let row = div().flex().items_center().gap_1().text_sm();
            let view = this.upgrade();
            let view = view.as_ref().map(|v| v.read(cx));
            let row = match view.and_then(|v| v.methods.get(&id)) {
                Some(method) => row.child(ApiWindow::method_label(method, px(40.))),
                None => row.child(div().w(px(12.)).child(mark)),
            };
            let status = view.and_then(|v| v.wb.statuses.get(&path).copied());
            let held = match any_picked && lit.contains(&id) {
                true => picks.clone(),
                false => Rc::new(vec![path.clone()]),
            };
            let label: SharedString = match (held.as_slice(), view) {
                ([one], Some(v)) => v.wb.name_of(one).into(),
                (all, _) => tf("{} items", &[&all.len()]).into(),
            };
            let show_more =
                !dragging && (hovered.as_ref() == Some(&id) || more_open.as_ref() == Some(&id));
            let on_click = {
                let (this, path) = (this.clone(), path.clone());
                move |event: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let path = path.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.row_click(path, folder, event, window, cx)
                    });
                }
            };
            let on_right = {
                let (this, path) = (this.clone(), path.clone());
                move |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    // As a click: its menu's Delete is then for it.
                    let _ = this.update(cx, |this, _| {
                        this.wb.tree_focus = true;
                        if folder {
                            this.wb.tree_folder = Some(path.clone());
                        }
                    });
                }
            };
            let on_hover = {
                let (this, id) = (this.clone(), id.clone());
                move |hovered: &bool, _: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| {
                        if *hovered {
                            this.hovered = Some(id.clone());
                        } else if this.hovered.as_ref() == Some(&id) {
                            this.hovered = None;
                        }
                        cx.notify();
                    });
                }
            };
            ListItem::new(("row", ix))
                .pl(px(8. + 14. * entry.depth() as f32))
                .py(px(2.))
                .when(lit.contains(&id), |r| r.bg(lit_bg))
                .map(|r| match &hint {
                    Some(DropAt::Beside(p, after)) if *p == path => match after {
                        true => r.border_b_2().border_color(accent),
                        false => r.border_t_2().border_color(accent),
                    },
                    Some(DropAt::Into(p)) if *p == path => r.border_2().border_color(accent),
                    _ => r,
                })
                .child(
                    row.w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .test_text(item.label.clone())
                                .child(item.label.clone()),
                        )
                        .children(status.map(|status| {
                            div()
                                .id(("row-status", ix))
                                .flex_none()
                                .text_xs()
                                .text_color(theme::color(status_rgb(status)))
                                .tooltip(|window, cx| {
                                    Tooltip::new(t("Last response")).build(window, cx)
                                })
                                .test_text(status.to_string())
                                .child(status.to_string())
                        })),
                )
                .when(show_more, |r| {
                    let (this, id) = (this.clone(), id.clone());
                    r.suffix(move |_, _| {
                        let (menu, open) = ((this.clone(), id.clone()), (this.clone(), id.clone()));
                        div()
                            // The row would take the press as its own click.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new(("tree-more", ix))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(Lucide::Ellipsis))
                                    .tooltip(t("More"))
                                    .dropdown_menu(move |m, window, cx| {
                                        row_menu(&menu.0, &menu.1, folder, m, window, cx)
                                    })
                                    .on_open_change(move |is_open, _, cx| {
                                        let id = open.1.clone();
                                        let _ = open.0.update(cx, |this, cx| {
                                            this.more_open = is_open.then_some(id);
                                            cx.notify();
                                        });
                                    }),
                            )
                            .into_any_element()
                    })
                })
                .on_click(on_click)
                .on_mouse_down(MouseButton::Right, on_right)
                .on_hover(on_hover)
                .on_drag(Held(held), move |_, _, _, cx| {
                    let label = label.clone();
                    cx.new(|_| HeldLabel(label))
                })
        });
        let menu_this = cx.entity().downgrade();
        let rows = rows.context_menu(move |_, entry, menu, window, cx| {
            row_menu(
                &menu_this,
                &entry.item().id,
                entry.is_folder(),
                menu,
                window,
                cx,
            )
        });
        div()
            .id("sidebar")
            .test_support()
            .w(px(260.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .children(self.title_bar_strip())
            .child(self.sidebar_views(cx))
            .child(self.env_bar(cx))
            .when(self.wb.show_history, |d| d.child(self.history_view(cx)))
            .when(!self.wb.show_history, |d| {
                d.child(self.sidebar_tools(cx)).child(
                    div()
                        .id("tree")
                        .flex_1()
                        .min_h_0()
                        .when(into_root, |d| d.border_2().border_color(accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| this.wb.tree_focus = true),
                        )
                        .on_mouse_down_out(cx.listener(|this, _, _, _| this.wb.tree_focus = false))
                        .on_drag_move::<Held>(cx.listener(Self::drag_over))
                        .on_drop::<Held>(cx.listener(Self::drop_held))
                        .children(self.empty_tree(cx))
                        .child(rows),
                )
            })
    }

    /// A first start: what to do with nothing here yet.
    fn empty_tree(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.wb.tree.is_empty() {
            return None;
        }
        let action = |id: &'static str, icon: Lucide, label: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .icon(Icon::new(icon))
                .label(label)
        };
        Some(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .p_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t("No requests yet.")),
                )
                .child(
                    action("empty-new-request", Lucide::FilePlus, t("New request")).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.wb.new_request();
                            this.changed(window, cx);
                        }),
                    ),
                )
                .child(
                    action("empty-import", Lucide::Import, t("Import…"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_import(window, cx))),
                ),
        )
    }
}
