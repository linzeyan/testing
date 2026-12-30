use std::time::Duration;

use apitool_core::appearance::{
    TITLE_BAR, TRAFFIC_LIGHTS, WINDOW_BUTTON, WINDOW_HANDLE, WINDOW_SIZE, window_fits,
};
use apitool_core::i18n::{t, tf};
use apitool_core::store::{WindowPlace, unix_now};
use apitool_core::workbench::chrome::{KEEP_DRAFTS, ProxyLook};
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::palette::ORANGE;
use apitool_core::workbench::switcher::Action as Act;
use apitool_core::workbench::tabs::{SettingsTab, Update};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::steady;
use crate::theme;
use crate::window::{
    ApiWindow, CloseTab, Duplicate, FindInResponse, ImportAny, NewRequest, OpenSettings, ReopenTab,
    SaveRequest, SendRequest, SideBySide, ToggleSidebar,
};

actions!(
    apitool,
    [
        Switcher,
        Shortcuts,
        NewCollection,
        SaveAs,
        SendDownload,
        CodePanel,
        FocusUrl,
        EditEnv,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        NextTab,
        PrevTab,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        Tab7,
        Tab8,
        LastTab,
        Quit
    ]
);

/// The rows that can be at the window's top, as high as their content makes them.
pub(crate) const TABS_ROW: Rems = rems(2.);
pub(crate) const CHIPS_ROW: Rems = rems(2.25);
/// The environment's colour, across the top.
pub(crate) const ENV_STRIP: Pixels = px(3.);
/// How often a run's clock moves while it goes on.
const CLOCK: Duration = Duration::from_millis(100);
/// How often an untouched window looks for a newer release, when that's on.
const UPDATE_CHECK: Duration = Duration::from_secs(3600);

pub fn bind(cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    let key = |mac_key, other| if mac { mac_key } else { other };
    let w = Some("ApiWindow");
    cx.bind_keys([
        KeyBinding::new(key("cmd-k", "ctrl-k"), Switcher, w),
        KeyBinding::new(key("cmd-/", "ctrl-/"), Shortcuts, w),
        KeyBinding::new(key("cmd-shift-n", "ctrl-shift-n"), NewCollection, w),
        KeyBinding::new(key("cmd-shift-s", "ctrl-shift-s"), SaveAs, w),
        KeyBinding::new(key("cmd-shift-enter", "ctrl-shift-enter"), SendDownload, w),
        KeyBinding::new(key("cmd-shift-g", "ctrl-shift-g"), CodePanel, w),
        KeyBinding::new(key("cmd-l", "ctrl-l"), FocusUrl, w),
        KeyBinding::new(key("cmd-e", "ctrl-e"), EditEnv, w),
        KeyBinding::new(key("cmd-+", "ctrl-+"), ZoomIn, w),
        // "+" unshifted on US keyboards.
        KeyBinding::new(key("cmd-=", "ctrl-="), ZoomIn, w),
        KeyBinding::new(key("cmd--", "ctrl--"), ZoomOut, w),
        KeyBinding::new(key("cmd-0", "ctrl-0"), ZoomReset, w),
        // Ctrl on a Mac too, as in its browsers: ⌘Tab belongs to the system.
        KeyBinding::new("ctrl-tab", NextTab, w),
        KeyBinding::new("ctrl-shift-tab", PrevTab, w),
        KeyBinding::new(key("cmd-1", "ctrl-1"), Tab1, w),
        KeyBinding::new(key("cmd-2", "ctrl-2"), Tab2, w),
        KeyBinding::new(key("cmd-3", "ctrl-3"), Tab3, w),
        KeyBinding::new(key("cmd-4", "ctrl-4"), Tab4, w),
        KeyBinding::new(key("cmd-5", "ctrl-5"), Tab5, w),
        KeyBinding::new(key("cmd-6", "ctrl-6"), Tab6, w),
        KeyBinding::new(key("cmd-7", "ctrl-7"), Tab7, w),
        KeyBinding::new(key("cmd-8", "ctrl-8"), Tab8, w),
        KeyBinding::new(key("cmd-9", "ctrl-9"), LastTab, w),
    ]);
    if mac {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    }
}

/// A key as people read it: the Mac's symbols there, else as printed on the keyboard,
/// `Ctrl+\` rather than GPUI's `ctrl-\`.
pub(crate) fn key_label(modifiers: &Modifiers, key: &str, mac: bool) -> String {
    let named = match key {
        "enter" if mac => "↩".to_owned(),
        "backspace" if mac => "⌫".to_owned(),
        "delete" if mac => "⌦".to_owned(),
        "escape" => "Esc".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "enter" | "backspace" | "delete" | "tab" | "space" => {
            let mut c = key.chars();
            c.next()
                .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
        }
        k => k.to_uppercase(),
    };
    if mac {
        let mut out = String::new();
        for (on, sign) in [
            (modifiers.control, "⌃"),
            (modifiers.alt, "⌥"),
            (modifiers.shift, "⇧"),
            (modifiers.platform, "⌘"),
        ] {
            if on {
                out.push_str(sign);
            }
        }
        return out + &named;
    }
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [
        (modifiers.control, "Ctrl"),
        (modifiers.alt, "Alt"),
        (modifiers.shift, "Shift"),
        (modifiers.platform, "Win"),
    ] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&named);
    parts.join("+")
}

/// The key bound to `action`, as `key_label` reads it.
pub(crate) fn key_of(action: &dyn Action, cx: &App) -> String {
    let mac = cx.platform_info().is_mac();
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let binding = keymap.bindings_for_action(action).next();
    binding
        .and_then(|b| b.keystrokes().first())
        .map_or(String::new(), |k| key_label(k.modifiers(), k.key(), mac))
}

/// The Mac's menu bar: the app's menu, then File, Request and View, each item one of the
/// shortcuts, so the menu and the keys can't come to do different things.
pub fn menus() -> Vec<Menu> {
    vec![
        Menu::new("apitool").items([
            MenuItem::action(t("App settings"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(t("Quit"), Quit),
        ]),
        Menu::new(t("File")).items([
            MenuItem::action(t("New request"), NewRequest),
            MenuItem::action(t("New collection"), NewCollection),
            MenuItem::action(t("Import…"), ImportAny),
            MenuItem::separator(),
            MenuItem::action(t("Save"), SaveRequest),
            MenuItem::action(t("Save as…"), SaveAs),
            MenuItem::action(t("Duplicate"), Duplicate),
            MenuItem::separator(),
            MenuItem::action(t("Close tab"), CloseTab),
            MenuItem::action(t("Reopen closed tab"), ReopenTab),
        ]),
        Menu::new(t("Request")).items([
            MenuItem::action(t("Send"), SendRequest),
            MenuItem::action(t("Send and download…"), SendDownload),
            MenuItem::separator(),
            MenuItem::action(t("Select the URL"), FocusUrl),
            MenuItem::action(t("Code"), CodePanel),
            MenuItem::action(t("Edit environment"), EditEnv),
        ]),
        Menu::new(t("View")).items([
            MenuItem::action(t("Go to a request, folder or action"), Switcher),
            MenuItem::action(t("Find in the response"), FindInResponse),
            MenuItem::separator(),
            MenuItem::action(t("Show or hide the sidebar"), ToggleSidebar),
            MenuItem::action(t("Side by side or stacked"), SideBySide),
            MenuItem::separator(),
            MenuItem::action(t("Keyboard shortcuts"), Shortcuts),
        ]),
    ]
}

/// The window as saved: maximized or full screen over its place from before. With none
/// saved, the default size centred on `screen`, maximized when it doesn't fit there (a
/// laptop at 150–175%: the status bar went under the taskbar).
pub fn window_bounds(saved: Option<WindowPlace>, screen: Bounds<Pixels>) -> WindowBounds {
    if let Some(p) = saved {
        let b = Bounds::new(point(px(p.x), px(p.y)), size(px(p.width), px(p.height)));
        return match (p.fullscreen, p.maximized) {
            (true, _) => WindowBounds::Fullscreen(b),
            (_, true) => WindowBounds::Maximized(b),
            _ => WindowBounds::Windowed(b),
        };
    }
    let wanted = size(px(WINDOW_SIZE[0]), px(WINDOW_SIZE[1]));
    let b = Bounds::centered_at(screen.center(), wanted);
    let room = [f32::from(screen.size.width), f32::from(screen.size.height)];
    match window_fits(WINDOW_SIZE, room) {
        true => WindowBounds::Windowed(b),
        false => WindowBounds::Maximized(b),
    }
}

/// What to save of the window: maximized or not, its place from before that.
pub fn place_of(bounds: WindowBounds) -> WindowPlace {
    let (b, maximized, fullscreen) = match bounds {
        WindowBounds::Windowed(b) => (b, false, false),
        WindowBounds::Maximized(b) => (b, true, false),
        WindowBounds::Fullscreen(b) => (b, false, true),
    };
    WindowPlace {
        x: b.origin.x.into(),
        y: b.origin.y.into(),
        width: b.size.width.into(),
        height: b.size.height.into(),
        maximized,
        fullscreen,
    }
}

/// The real window's options: where it was, under a title bar the content runs into on a
/// Mac, as Finder's and Xcode's do. Elsewhere without one, unless `system_title_bar`.
pub fn window_options(
    saved: Option<WindowPlace>,
    system_title_bar: bool,
    cx: &App,
) -> WindowOptions {
    let mac = cx.platform_info().is_mac();
    let screen = cx.primary_display().map_or_else(
        || Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))),
        |d| d.bounds(),
    );
    WindowOptions {
        window_bounds: Some(window_bounds(saved, screen)),
        titlebar: Some(TitlebarOptions {
            title: Some("apitool".into()),
            appears_transparent: mac || !system_title_bar,
            traffic_light_position: mac.then(|| point(px(10.), px(9.))),
        }),
        window_decorations: Some(decorations(system_title_bar)),
        ..Default::default()
    }
}

/// Linux: whose frame the window has.
fn decorations(system: bool) -> WindowDecorations {
    match system {
        true => WindowDecorations::Server,
        false => WindowDecorations::Client,
    }
}

/// What only the real window has: the menu bar, the title bar, the update checks.
pub fn started(view: &Entity<ApiWindow>, cx: &mut App) {
    let mac = cx.platform_info().is_mac();
    cx.set_menus(menus());
    let repaint = view.update(cx, |v, _| {
        v.chrome.in_title_bar = mac;
        v.chrome.frameless = (!mac).then_some(!v.wb.appearance.system_title_bar);
        v.wb.auto_update();
        v.repaint.clone()
    });
    repaint.now();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(UPDATE_CHECK).await;
            repaint.now();
        }
    })
    .detach();
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
}

/// What the window keeps of its own for the chrome: the switcher's and History's fields,
/// the code panel, and the timers that are running.
pub(crate) struct ChromeFields {
    pub switch: Entity<InputState>,
    pub history_filter: Entity<InputState>,
    pub code: Entity<EditorState>,
    pub(crate) code_shown: String,
    pub(crate) code_ok: bool,
    pub(crate) switching: bool,
    /// macOS: the content runs under a transparent title bar.
    pub in_title_bar: bool,
    /// `in_title_bar`, and not in full screen, where the Mac hides the traffic lights.
    pub(crate) title_bar: bool,
    /// Windows and Linux: whether the window is without the system's title bar. `None`
    /// where that's no choice, as on a Mac.
    pub frameless: Option<bool>,
    /// The top row is the title bar: it has the window's buttons and moves the window.
    pub(crate) own_bar: bool,
    /// Linux: the top row is held, and the window follows once the pointer moves.
    held: bool,
    status_timer: bool,
    drafts_timer: bool,
    clock_timer: bool,
}

impl ChromeFields {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<ApiWindow>,
    ) -> (Self, Vec<Subscription>) {
        let switch = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("Go to a request, folder, environment or action"))
        });
        let history_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("Filter by name or URL")));
        let code = cx.new(|cx| EditorState::new(window, cx).soft_wrap(false));
        let subscriptions = vec![
            cx.subscribe_in(&switch, window, ApiWindow::switch_event),
            cx.subscribe_in(&history_filter, window, ApiWindow::history_filter_event),
        ];
        let fields = Self {
            switch,
            history_filter,
            code,
            code_shown: String::new(),
            code_ok: false,
            switching: false,
            in_title_bar: false,
            title_bar: false,
            frameless: None,
            own_bar: false,
            held: false,
            status_timer: false,
            drafts_timer: false,
            clock_timer: false,
        };
        (fields, subscriptions)
    }
}

impl ApiWindow {
    pub(crate) fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    /// Nothing over the window takes the keys.
    fn free(&self) -> bool {
        self.wb.dialog.is_none() && self.wb.env_editor.is_none()
    }

    fn zoom(&mut self, step: Option<f32>, window: &mut Window, cx: &mut Context<Self>) {
        if self.free() {
            self.wb.zoom(step);
            theme::set(&self.wb.appearance, window, cx);
            cx.notify();
        }
    }

    fn step_tab(
        &mut self,
        numbered: Option<usize>,
        next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.free() {
            self.wb.step_tab(
                numbered,
                next && numbered.is_none(),
                !next && numbered.is_none(),
            );
            self.changed(window, cx);
        }
    }

    fn chrome_act(&mut self, action: Act, window: &mut Window, cx: &mut Context<Self>) {
        if self.free() {
            self.wb.act(action);
            self.changed(window, cx);
        }
    }

    /// Like a browser's address bar: focused and selected, so typing replaces it.
    fn focus_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wb.open.is_some() && self.free() {
            self.url.update(cx, |u, cx| {
                u.focus(window, cx);
                u.select_all(window, cx);
            });
        }
    }

    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.wb.open else { return };
        let busy = self.wb.pending.iter().any(|p| p.path == open.path);
        if self.free()
            && !self.wb.folder_shown
            && !self.streaming()
            && open.draft.method != "GRPC"
            && !busy
        {
            self.wb.ask_download();
            self.changed(window, cx);
        }
    }

    /// Quitting, or closing the window: unsaved edits kept, the window's place saved. A
    /// folder page's unsaved edits are asked about first, and the window stays.
    pub(crate) fn closing(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let close = self.wb.closing();
        if close {
            self.wb.ws.save_window(&place_of(window.window_bounds()));
        } else {
            self.changed(window, cx);
        }
        close
    }

    /// The chrome's keys, on the window's root.
    pub(crate) fn chrome_actions(&self, root: Div, cx: &mut Context<Self>) -> Div {
        root.on_action(cx.listener(|this, _: &Switcher, w, cx| {
            if this.free() {
                this.wb.dialog = Some(Dialog::Switch {
                    query: String::new(),
                    selected: 0,
                });
                this.changed(w, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &Shortcuts, w, cx| this.chrome_act(Act::Shortcuts, w, cx)))
        .on_action(
            cx.listener(|this, _: &NewCollection, w, cx| this.chrome_act(Act::NewFolder, w, cx)),
        )
        .on_action(cx.listener(|this, _: &SaveAs, w, cx| {
            if this.free() && !this.wb.folder_shown {
                this.wb.ask_save_as();
                this.changed(w, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &SendDownload, w, cx| this.download(w, cx)))
        .on_action(cx.listener(|this, _: &CodePanel, _, cx| {
            if this.wb.open.is_some() {
                this.wb.code = !this.wb.code;
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &FocusUrl, w, cx| this.focus_url(w, cx)))
        .on_action(cx.listener(|this, _: &EditEnv, w, cx| {
            if this.free() {
                this.edit_env(this.wb.active_env.clone(), &[], w, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &ZoomIn, w, cx| this.zoom(Some(1.0), w, cx)))
        .on_action(cx.listener(|this, _: &ZoomOut, w, cx| this.zoom(Some(-1.0), w, cx)))
        .on_action(cx.listener(|this, _: &ZoomReset, w, cx| this.zoom(None, w, cx)))
        .on_action(cx.listener(|this, _: &NextTab, w, cx| this.step_tab(None, true, w, cx)))
        .on_action(cx.listener(|this, _: &PrevTab, w, cx| this.step_tab(None, false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab1, w, cx| this.step_tab(Some(0), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab2, w, cx| this.step_tab(Some(1), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab3, w, cx| this.step_tab(Some(2), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab4, w, cx| this.step_tab(Some(3), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab5, w, cx| this.step_tab(Some(4), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab6, w, cx| this.step_tab(Some(5), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab7, w, cx| this.step_tab(Some(6), false, w, cx)))
        .on_action(cx.listener(|this, _: &Tab8, w, cx| this.step_tab(Some(7), false, w, cx)))
        .on_action(cx.listener(|this, _: &LastTab, w, cx| this.step_tab(Some(8), false, w, cx)))
        .on_action(cx.listener(|this, _: &Quit, w, cx| {
            if this.closing(w, cx) {
                cx.quit();
            }
        }))
    }

    /// What the background loop does besides taking results in: a repeat's next send, the
    /// update check and the remote sync when they are due.
    pub(crate) fn background(&mut self) {
        let repaint = self.repaint.clone();
        self.wb.tick_repeat(&repaint);
        let update = &self.wb.update;
        if self.wb.auto_update
            && !matches!(update, Update::Checking | Update::Installing(_))
            && (self.wb.updates).due(unix_now(), !matches!(update, Update::Idle))
        {
            self.wb.check_updates(&repaint);
        }
        self.wb.auto_sync(&repaint);
    }

    /// Calls `then` on the window after `wait`.
    fn after(
        &self,
        wait: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                then(this, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Before each frame: the timers the chrome needs (a message's fade, the unsaved
    /// edits' write, a run's clock) and the title bar.
    pub(crate) fn tick_chrome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chrome.title_bar = self.chrome.in_title_bar && !window.is_fullscreen();
        // The desktop has the last word there: one without title bars gives none, whatever
        // is asked for.
        if cfg!(target_os = "linux") && self.chrome.frameless.is_some() {
            let own = matches!(window.window_decorations(), Decorations::Client { .. });
            if !own {
                window.set_client_inset(px(0.));
            }
            self.chrome.frameless = Some(own);
        }
        self.chrome.own_bar = self.chrome.frameless == Some(true) && !window.is_fullscreen();
        let (failed, left) = self.wb.status_now();
        if !self.wb.status.is_empty() && !failed && !self.chrome.status_timer {
            self.chrome.status_timer = true;
            self.after(left, window, cx, |this, _, _| {
                this.chrome.status_timer = false
            });
        }
        // A while after an edit, not only on quitting: a kill loses at most that while.
        if self.wb.drafts_due.is_none()
            && !self.chrome.drafts_timer
            && self.wb.drafts() != self.wb.kept_drafts
        {
            self.chrome.drafts_timer = true;
            self.wb.drafts_due = Some(std::time::Instant::now() + KEEP_DRAFTS);
            self.after(KEEP_DRAFTS, window, cx, |this, _, _| {
                this.chrome.drafts_timer = false;
                this.wb.drafts_due = Some(std::time::Instant::now());
                this.wb.keep_drafts_when_due();
            });
        }
        let running = (self.wb.runner.as_ref())
            .and_then(|r| r.run.as_ref())
            .is_some_and(|run| run.finished.is_none());
        if running && self.runner_in_front() && !self.chrome.clock_timer {
            self.chrome.clock_timer = true;
            self.after(CLOCK, window, cx, |this, _, _| {
                this.chrome.clock_timer = false
            });
        }
        self.sync_code(window, cx);
    }

    /// The open request's repeat, while one goes on: every so many seconds.
    pub(crate) fn repeating(&self) -> Option<u64> {
        let open = self.wb.open.as_ref()?;
        let r = self.wb.repeat.as_ref().filter(|r| r.path == open.path)?;
        Some(r.every.as_secs())
    }

    pub(crate) fn stop_repeat_button(&self, every: u64, cx: &mut Context<Self>) -> Button {
        Button::new("stop-repeat")
            .outline()
            .label(t("Stop repeat"))
            .tooltip(tf("Sending every {} s", &[&every]))
            .on_click(cx.listener(|this, _, w, cx| {
                this.wb.repeat = None;
                this.changed(w, cx);
            }))
    }

    /// Send ⏷ beside Send: to a file, or again and again.
    pub(crate) fn send_more(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let open = self.wb.open.as_ref()?;
        if self.streaming() || open.draft.method == "GRPC" {
            return None;
        }
        let pending = self.wb.pending.iter().any(|p| p.path == open.path);
        let this = cx.entity().downgrade();
        let focus = self.focus.clone();
        let mut intervals = vec![1, 5, 10, 30, 60];
        if !intervals.contains(&self.wb.repeat_secs) {
            intervals.push(self.wb.repeat_secs);
            intervals.sort_unstable();
        }
        let button = Button::new("send-more")
            .ghost()
            .compact()
            .icon(IconName::ChevronDown)
            .tooltip(t("More send options"))
            .disabled(pending)
            .dropdown_menu(move |menu, _, _| {
                let download = this.clone();
                let mut menu = menu.action_context(focus.clone()).item(
                    PopupMenuItem::new(t("Send and download…"))
                        .action(Box::new(SendDownload))
                        .on_click(move |_, w, cx| {
                            let _ = download.update(cx, |this, cx| this.download(w, cx));
                        }),
                );
                menu = menu.separator();
                for secs in intervals.clone() {
                    let this = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tf("Repeat every {} s", &[&secs])).on_click(
                            move |_, w, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.wb.repeat_secs = secs;
                                    this.wb.start_repeat();
                                    this.wb.tick_repeat(&this.repaint.clone());
                                    this.changed(w, cx);
                                });
                            },
                        ),
                    );
                }
                menu
            });
        Some(button)
    }

    /// Room for the traffic lights at the left of the top row, when the sidebar isn't
    /// there to take it.
    pub(crate) fn traffic_lights(&self) -> Pixels {
        match self.chrome.title_bar && self.wb.hide_sidebar {
            true => px(TRAFFIC_LIGHTS),
            false => px(0.),
        }
    }

    /// The sidebar's top: under the traffic lights, and where the window is dragged by.
    pub(crate) fn title_bar_strip(&self) -> Option<impl IntoElement> {
        self.chrome.title_bar.then(|| {
            div()
                .id("title-bar")
                .h(px(TITLE_BAR))
                .flex_none()
                .window_control_area(WindowControlArea::Drag)
        })
    }

    /// Settings › General: at once on Linux; on Windows a window keeps the title bar it
    /// was made with.
    pub(crate) fn set_system_title_bar(&mut self, on: bool, window: &Window) {
        self.wb.appearance.system_title_bar = on;
        window.request_decorations(decorations(on));
    }

    /// How far down the window's own buttons go: the height of the row they end, the
    /// pages' `chips` or the tabs, and of the environment's strip above it.
    pub(crate) fn own_bar_height(&self, chips: bool, window: &Window) -> Pixels {
        let row = match chips {
            true => CHIPS_ROW,
            false => TABS_ROW,
        };
        let strip = match self.wb.env_rgb() {
            Some(_) => ENV_STRIP,
            None => px(0.),
        };
        row.to_pixels(window.rem_size()) + strip
    }

    /// A stretch of the top row that is the title bar: it moves the window, and a double
    /// click maximizes it. Windows does both itself where it's told the title bar is.
    pub(crate) fn drag_area(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let area = (div().id(id)).window_control_area(WindowControlArea::Drag);
        if !cfg!(target_os = "linux") {
            return area;
        }
        area.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, e: &MouseDownEvent, window, _| {
                this.chrome.held = e.click_count == 1;
                if e.click_count == 2 {
                    window.zoom_window();
                }
            }),
        )
        .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, _| {
            if std::mem::take(&mut this.chrome.held) && e.pressed_button == Some(MouseButton::Left)
            {
                window.start_window_move();
            }
        }))
        .on_mouse_down(MouseButton::Right, |e, window, _| {
            window.show_window_menu(e.position)
        })
    }

    /// The end of the top row: `room` for the window's buttons, and the handle beside them.
    pub(crate) fn bar_end(&self, room: Pixels, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        self.drag_area("window-handle", cx)
            .test_support()
            .w(px(WINDOW_HANDLE) + room)
            .h_full()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border)
    }

    /// The window's buttons, in its top corner. Over an open dialog too, as the system's
    /// are, with the row beside them: the window can still be moved, minimized and closed.
    pub(crate) fn window_buttons(
        &self,
        height: Pixels,
        dialog: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let ink = match window.is_window_active() {
            true => theme.foreground,
            false => theme.muted_foreground,
        };
        let (pointed, pressed) = (theme.secondary_hover, theme.secondary_active);
        type Act = fn(&mut ApiWindow, &mut Window, &mut Context<ApiWindow>);
        let button = |id, label: &'static str, icon, area, act: Act| {
            let (ink_on, pointed, pressed) = match area {
                WindowControlArea::Close => (
                    gpui_kit::white(),
                    theme::color([196, 43, 28]),
                    theme::color([200, 64, 49]),
                ),
                _ => (theme.foreground, pointed, pressed),
            };
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                // Windows takes the first area under the pointer, and the row's is there too.
                .occlude()
                .window_control_area(area)
                .w(px(WINDOW_BUTTON))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(ink)
                .hover(|s| s.bg(pointed).text_color(ink_on))
                .active(|s| s.bg(pressed).text_color(ink_on))
                // Windows presses them itself.
                .when(!cfg!(windows), |b| {
                    b.on_click(cx.listener(move |this, _, window, cx| act(this, window, cx)))
                })
                .test_support()
                .child(Icon::new(icon).small())
        };
        let minimize = button(
            "window-minimize",
            t("Minimize"),
            IconName::WindowMinimize,
            WindowControlArea::Min,
            |_, window, _| window.minimize_window(),
        );
        let (label, icon) = match window.is_maximized() {
            true => (t("Restore"), IconName::WindowRestore),
            false => (t("Maximize"), IconName::WindowMaximize),
        };
        let maximize = button(
            "window-maximize",
            label,
            icon,
            WindowControlArea::Max,
            |_, window, _| window.zoom_window(),
        );
        let close = button(
            "window-close",
            t("Close window"),
            IconName::WindowClose,
            WindowControlArea::Close,
            |this, window, cx| {
                if this.closing(window, cx) {
                    window.remove_window();
                }
            },
        );
        let rest = dialog.then(|| {
            let rest = self.drag_area("title-bar-over-dialog", cx);
            rest.occlude().flex_1().h_full()
        });
        div()
            .absolute()
            .top_0()
            .right_0()
            .when(dialog, |bar| bar.left_0())
            .h(height)
            .flex()
            .children(rest)
            .children([minimize, maximize, close])
    }

    /// Settings, sync, an update, the proxy, the layout's toggles, the last message, RAM,
    /// the workspace's path and an error with its own cell at the right end.
    pub(crate) fn status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (failed, _) = self.wb.status_now();
        let capture = self.capture_bar(cx).into_any_element();
        let border = cx.theme().border;
        let sep = || div().h(px(14.)).w(px(1.)).bg(border);
        let settings = Button::new("status-settings")
            .ghost()
            .xsmall()
            .icon(Icon::new(Lucide::Settings))
            .tooltip(tf("Settings ({})", &[&key_of(&OpenSettings, cx)]))
            .on_click(cx.listener(|this, _, w, cx| this.open_settings(None, w, cx)));
        let sync = self.wb.remote.is_set().then(|| {
            let icon = match self.wb.syncing {
                true => Lucide::Hourglass,
                false => Lucide::RefreshCw,
            };
            let hint = tf(
                "Sync with {} on {}",
                &[&self.wb.remote.path(), &self.wb.remote.provider.name()],
            );
            Button::new("status-sync")
                .ghost()
                .xsmall()
                .icon(Icon::new(icon))
                .tooltip(hint)
                .on_click(cx.listener(|this, _, w, cx| {
                    this.wb.start_sync(&this.repaint.clone(), None);
                    this.changed(w, cx);
                }))
        });
        let update = self.wb.update_news().map(|(version, hint)| {
            Button::new("status-update")
                .ghost()
                .xsmall()
                .icon(Icon::new(Lucide::CircleArrowUp))
                .label(version)
                .text_color(theme::color(apitool_core::workbench::palette::GREEN))
                .tooltip(hint)
                .on_click(cx.listener(|this, _, w, cx| {
                    this.open_settings(Some(SettingsTab::Updates), w, cx)
                }))
        });
        let (proxy, look, hover) = self.wb.proxy_label();
        let proxy = Button::new("status-proxy")
            .ghost()
            .xsmall()
            .icon(Icon::new(Lucide::Globe))
            .label(proxy)
            .when(look == ProxyLook::Direct, |b| {
                b.text_color(theme::color(ORANGE))
            })
            .when(look == ProxyLook::Insecure, |b| {
                b.text_color(cx.theme().danger)
            })
            .tooltip(hover)
            .on_click(
                cx.listener(|this, _, w, cx| this.open_settings(Some(SettingsTab::Network), w, cx)),
            );
        let sidebar_key = key_of(&ToggleSidebar, cx);
        let sidebar = Button::new("status-sidebar")
            .ghost()
            .xsmall()
            .icon(Icon::new(Lucide::PanelLeft))
            .selected(!self.wb.hide_sidebar)
            .tooltip(format!(
                "{} ({sidebar_key})",
                t("Show or hide collections and history, for more room")
            ))
            .on_click(cx.listener(|this, _, w, cx| {
                this.wb.hide_sidebar = !this.wb.hide_sidebar;
                this.wb.save_state();
                this.changed(w, cx);
            }));
        let beside = self.wb.side_by_side && !self.narrow;
        let layout_key = key_of(&SideBySide, cx);
        let place = |id: &'static str, side: bool, icon: Lucide, hint: String| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(Icon::new(icon))
                .selected(beside == side)
                .tooltip(format!("{hint} ({layout_key})"))
                .on_click(cx.listener(move |this, _, w, cx| {
                    (this.wb.side_by_side, this.wb.hide_response) = (side, false);
                    this.wb.save_state();
                    this.changed(w, cx);
                }))
        };
        let below = place(
            "status-below",
            false,
            Lucide::PanelBottom,
            t("The response under the request").into(),
        );
        let beside_hint = match self.narrow {
            true => {
                t("The window is too narrow: the response is under the request until it is wider")
            }
            false => t("The response beside the request"),
        };
        let side = place("status-beside", true, Lucide::Columns2, beside_hint.into())
            .disabled(self.narrow);
        let message = (!self.wb.status.is_empty() && !failed).then(|| {
            div()
                .flex()
                .flex_none()
                .max_w(px(480.))
                .items_center()
                .gap_1()
                .child(sep())
                .child(
                    div()
                        .id("status-message")
                        .aria_label(self.wb.status.clone())
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .child(self.wb.status.clone()),
                )
        });
        let ram = memory_stats::memory_stats().map(|m| {
            let mb = m.physical_mem as f64 / 1_048_576.0;
            div()
                .id("status-ram")
                .aria_label(format!("RAM {mb:.0} MB"))
                .test_support()
                .flex_none()
                .text_color(muted)
                .child(ram_cell(mb))
        });
        let root = self.wb.ws.root.display().to_string();
        let path = div()
            .id("status-path")
            .aria_label(root.clone())
            .test_support()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_color(muted)
            .child(root);
        let error = failed.then(|| {
            div()
                .flex()
                .flex_none()
                .max_w(px(480.))
                .items_center()
                .gap_1()
                .child(sep())
                .child(
                    div()
                        .id("status-error")
                        .aria_label(self.wb.status.clone())
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().danger)
                        .child(self.wb.status.clone()),
                )
                .child(
                    Button::new("status-dismiss")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t("Dismiss"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.wb.status.clear();
                            cx.notify();
                        })),
                )
        });
        div()
            .id("status-bar")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(28.))
            .text_xs()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(settings)
            .children(sync)
            .children(update)
            .child(proxy)
            .child(sep())
            .child(sidebar)
            .child(sep())
            .child(below)
            .child(side)
            .child(sep())
            .child(capture)
            .child(sep())
            .children(ram.map(|r| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(r)
                    .child(sep())
            }))
            .child(path)
            .children(message)
            .children(error)
    }
}

pub(crate) fn ram_cell(mb: f64) -> Div {
    steady(&["RAM 0000 MB"]).child(format!("RAM {mb:.0} MB"))
}
