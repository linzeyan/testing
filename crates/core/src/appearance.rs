//! How the app looks, chosen in Settings: theme, fonts and text size.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Appearance {
    pub theme: Theme,
    /// A system font family for the interface; empty: the built-in one.
    pub ui_font: String,
    /// For bodies, scripts and snippets; empty: the built-in monospace.
    pub code_font: String,
    /// Body text in points; headings and small text keep their proportion to it.
    pub size: f32,
    pub language: crate::i18n::Lang,
    /// Windows and Linux: the window has the system's title bar. Without it the tabs' row
    /// is the title bar, with the window's buttons at its end.
    pub system_title_bar: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            ui_font: String::new(),
            code_font: String::new(),
            size: DEFAULT_SIZE,
            language: crate::i18n::Lang::English,
            system_title_bar: false,
        }
    }
}

/// egui's own body size.
pub const DEFAULT_SIZE: f32 = 13.0;
pub const SIZES: std::ops::RangeInclusive<f32> = 9.0..=24.0;

/// macOS: the height of a standard window's title bar, and how far its traffic lights
/// reach in from the left, in points. The row merged into the title bar is as tall, and
/// starts clear of the lights.
pub const TITLE_BAR: f32 = 28.0;
pub const TRAFFIC_LIGHTS: f32 = 78.0;
/// The window's own buttons where the system's title bar is hidden (Windows and Linux):
/// each one's width, as the system's, and the row kept free beside them, to move the
/// window by however many tabs are open.
pub const WINDOW_BUTTON: f32 = 46.0;
pub const WINDOW_HANDLE: f32 = 40.0;

/// The window's size on first start, and to un-maximize to when it was never seen otherwise.
pub const WINDOW_SIZE: [f32; 2] = [1200.0, 800.0];

/// Whether a window `outer` (width, height) fits on a screen that size. The default size
/// suits a desktop monitor, but at 150–175% on a laptop it ran under the taskbar, hiding
/// the status bar. ponytail: the work area isn't known, so a fixed allowance stands in for
/// a taskbar or dock plus where the system puts a new window (Windows cascades it ~120
/// points down).
pub fn window_fits(outer: [f32; 2], screen: [f32; 2]) -> bool {
    outer[0] <= screen[0] && outer[1] + 160.0 <= screen[1]
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}
