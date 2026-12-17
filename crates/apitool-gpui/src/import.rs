use std::path::{Path, PathBuf};

use apitool_core::i18n::t;
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::editor::Format;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::window::{ApiWindow, ImportAny, OpenSettings};

/// The import dialog's text, as typed or pasted.
pub(crate) struct ImportFields {
    pub(crate) text: Entity<TextareaState>,
    /// The dialog was open at the last sync.
    open: bool,
    _subscription: Subscription,
}

impl ImportFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let text =
            cx.new(|cx| TextareaState::new(window, cx).placeholder(t("JSON, YAML or a path")));
        let subscription = cx.subscribe_in(&text, window, |this, text, event, _, cx| {
            if let (InputEvent::Change, Some(Dialog::Paste { text: typed, .. })) =
                (event, &mut this.wb.dialog)
            {
                *typed = text.read(cx).value().to_string();
                cx.notify();
            }
        });
        Self {
            text,
            open: false,
            _subscription: subscription,
        }
    }
}

impl ApiWindow {
    pub(crate) fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.dialog = Some(Dialog::Paste {
            text: String::new(),
            note: String::new(),
        });
        self.sync(window, cx);
        cx.notify();
    }

    /// Ready for Cmd+V as the dialog opens; what the workbench clears after an import, the
    /// field clears too.
    pub(crate) fn sync_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.import_ui.text.clone();
        let focused = field.read(cx).focus_handle(cx).is_focused(window);
        match &self.wb.dialog {
            Some(Dialog::Paste { text, .. }) => {
                if field.read(cx).value().as_ref() != text.as_str() {
                    let text = text.clone();
                    field.update(cx, |f, cx| f.set_value(text, window, cx));
                }
                if !self.import_ui.open {
                    field.update(cx, |f, cx| f.focus(window, cx));
                }
                self.import_ui.open = true;
            }
            _ => {
                if focused {
                    window.focus(&self.focus, cx);
                }
                self.import_ui.open = false;
            }
        }
    }

    /// Imports the JSON or YAML, or the file or folder at the path: what the dialog's
    /// Import, its file and folder pickers and a drop on it all come to.
    pub(crate) fn import(&mut self, input: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.submit_import(input);
        self.sync(window, cx);
        cx.notify();
    }

    pub(crate) fn dropped(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.wb.dialog, Some(Dialog::Paste { .. })) {
            return;
        }
        if let Some(path) = paths.paths().first() {
            self.import(&path.display().to_string(), window, cx);
        }
    }

    fn choose_import(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                let _ = this.update_in(cx, |this, window, cx| this.import(&path, window, cx));
            }
        })
        .detach();
    }

    pub(crate) fn paste_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Some(Dialog::Paste { text, note }) = &self.wb.dialog else {
            return None;
        };
        let typed = !text.trim().is_empty();
        let card = Self::card(cx)
            .w(px(560.))
            .child(
                div()
                    .font_semibold()
                    .child(t("Import a collection or spec")),
            )
            .child(div().text_sm().child(t(
                "A Postman collection, environment or globals (v2.1, or a v3 folder), \
                 an OpenAPI 3 / Swagger 2 spec, an Insomnia v4/v5 export or a HAR from \
                 the browser's devtools: choose the file or folder, paste it or its \
                 path, or drop it here. Nothing already here is replaced. A curl \
                 command goes into the URL bar instead.",
            )))
            .child(
                Textarea::new(&self.import_ui.text)
                    .h(px(160.))
                    .font_family(cx.theme().mono_font_family.clone()),
            )
            .when(!note.is_empty(), |card| {
                card.child(
                    div()
                        .id("paste-note")
                        .max_h(px(200.))
                        .overflow_y_scroll()
                        .text_sm()
                        .text_color(theme::color(apitool_core::workbench::palette::ORANGE))
                        .child(note.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("paste-import")
                            .primary()
                            .label(t("Import"))
                            .disabled(!typed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(Dialog::Paste { text, .. }) = &this.wb.dialog {
                                    let text = text.clone();
                                    this.import(&text, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("paste-file")
                            .ghost()
                            .icon(IconName::File)
                            .label(t("Choose file…"))
                            .tooltip(t("Pick the exported file instead of pasting it"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_import(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("paste-folder")
                            .ghost()
                            .icon(IconName::FolderOpen)
                            .label(t("Choose folder…"))
                            .tooltip(t(
                                "A Postman v3 collection folder, or a Native Git workspace \
                                 with its environments and globals",
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_import(true, window, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("paste-close")
                            .label(t("Close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.dialog = None;
                                this.sync(window, cx);
                                cx.notify();
                            })),
                    ),
            );
        Some(card)
    }

    /// Asks where to save the requests under `dir` as `format`.
    pub(crate) fn export_to(
        &mut self,
        dir: PathBuf,
        format: Format,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (file, _) = format.file(&self.wb.export_name(&dir));
        let home = std::env::home_dir().unwrap_or_else(|| self.wb.ws.root.clone());
        let picked = cx.prompt_for_new_path(&home, Some(&file));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(to))) = picked.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.exported(&dir, format, &to, window, cx)
                });
            }
        })
        .detach();
    }

    /// Writes the export where the save dialog said.
    pub(crate) fn exported(
        &mut self,
        dir: &Path,
        format: Format,
        to: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.wb.export(dir, format, to);
        self.sync(window, cx);
        cx.notify();
    }

    fn copy_as(&mut self, dir: &Path, format: Format, cx: &mut Context<Self>) {
        if let Some(text) = self.wb.copy_text(dir, format) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// The sidebar's ⋯: what applies to all collections, and the screens without a place
    /// of their own yet.
    pub(crate) fn more_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let root = self.wb.ws.collections();
        let focus = self.focus.clone();
        Button::new("more")
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .tooltip(t("All collections"))
            .dropdown_menu(move |menu, window, cx| {
                let act = |f: fn(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>)| {
                    let this = this.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| f(this, window, cx));
                    }
                };
                let (copy_this, copy_root) = (this.clone(), root.clone());
                let (export_this, export_root) = (this.clone(), root.clone());
                let run_root = root.clone();
                let run_this = this.clone();
                menu.action_context(focus.clone())
                    .submenu(t("Copy as"), window, cx, move |mut menu, _, _| {
                        for format in Format::ALL {
                            let (this, root) = (copy_this.clone(), copy_root.clone());
                            menu = menu.item(PopupMenuItem::new(format.name()).on_click(
                                move |_, _, cx| {
                                    let _ =
                                        this.update(cx, |this, cx| this.copy_as(&root, format, cx));
                                },
                            ));
                        }
                        menu
                    })
                    .submenu(t("Export"), window, cx, move |mut menu, _, _| {
                        for format in Format::ALL {
                            let (this, root) = (export_this.clone(), export_root.clone());
                            let label = format!("{}…", format.name());
                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.export_to(root.clone(), format, window, cx)
                                    });
                                },
                            ));
                        }
                        menu
                    })
                    .separator()
                    .menu(t("Import…"), Box::new(ImportAny))
                    .item(PopupMenuItem::new(t("Run all collections")).on_click(
                        move |_, window, cx| {
                            let _ = run_this.update(cx, |this, cx| {
                                this.wb.open_runner(run_root.clone());
                                this.sync(window, cx);
                                cx.notify();
                            });
                        },
                    ))
                    .item(
                        PopupMenuItem::new(t("Cookies"))
                            .on_click(act(|this, w, cx| this.open_cookies(w, cx))),
                    )
                    .separator()
                    .menu(t("App settings"), Box::new(OpenSettings))
            })
    }
}
