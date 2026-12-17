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
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            ui_font: String::new(),
            code_font: String::new(),
            size: DEFAULT_SIZE,
            language: crate::i18n::Lang::English,
        }
    }
}

/// egui's own body size.
pub const DEFAULT_SIZE: f32 = 13.0;
pub const SIZES: std::ops::RangeInclusive<f32> = 9.0..=24.0;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}
