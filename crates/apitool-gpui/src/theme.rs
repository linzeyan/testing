//! The egui edition's look (`src/appearance.rs` `mac_visuals`): macOS's system colours, on
//! every platform.

use apitool_core::appearance::{Appearance, DEFAULT_SIZE, Theme as Look};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Rgba, SharedString, Window, px, rgb};

fn gray(dark: bool, d: u8, l: u8) -> Hsla {
    let v = u32::from(if dark { d } else { l });
    rgb(v << 16 | v << 8 | v).into()
}

pub fn color([r, g, b]: [u8; 3]) -> Hsla {
    rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into()
}

pub fn accent(dark: bool) -> Hsla {
    match dark {
        true => color([10, 132, 255]),
        false => color([0, 122, 255]),
    }
}

/// `a` moved `t` of the way to `b`.
fn blend(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let mix = |x: f32, y: f32| x + (y - x) * t;
    Rgba {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: 1.0,
    }
    .into()
}

pub fn apply(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    palette(cx);
}

/// Settings > General: the theme, fonts and text size picked there. The text size scales
/// the component theme's own sizes, as egui's scales its styles.
pub fn set(a: &Appearance, window: &mut Window, cx: &mut App) {
    match a.theme {
        Look::System => Theme::sync_system_appearance(Some(window), cx),
        Look::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        Look::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
    palette(cx);
    let base = Theme::default();
    let scale = a.size / DEFAULT_SIZE;
    let font = |picked: &str, default: &SharedString| match picked.is_empty() {
        true => default.clone(),
        false => SharedString::from(picked.to_owned()),
    };
    Theme::update(cx, |t| {
        t.font_family = font(&a.ui_font, &base.font_family);
        t.mono_font_family = font(&a.code_font, &base.mono_font_family);
        t.font_size = base.font_size * scale;
        t.mono_font_size = base.mono_font_size * scale;
    });
}

fn palette(cx: &mut App) {
    let dark = Theme::global(cx).mode == ThemeMode::Dark;
    let content = gray(dark, 30, 246);
    let accent = accent(dark);
    let label = gray(dark, 223, 34);
    Theme::update(cx, |t| {
        t.radius = px(5.);
        t.background = content;
        t.foreground = label;
        t.muted_foreground = label.opacity(0.6);
        t.border = gray(dark, 56, 218);
        t.input = gray(dark, 62, 200);
        t.sidebar = gray(dark, 42, 234);
        t.sidebar_foreground = label;
        t.sidebar_border = gray(dark, 56, 218);
        t.primary = accent;
        t.primary_hover = blend(accent, gray(dark, 255, 0), 0.1);
        t.primary_active = blend(accent, gray(dark, 0, 255), 0.1);
        t.primary_foreground = gray(dark, 255, 255);
        t.button_primary = accent;
        t.button_primary_hover = blend(accent, gray(dark, 255, 0), 0.1);
        t.button_primary_active = blend(accent, gray(dark, 0, 255), 0.1);
        t.button_primary_foreground = gray(dark, 255, 255);
        t.secondary = gray(dark, 72, 255);
        t.secondary_hover = gray(dark, 84, 252);
        t.secondary_active = gray(dark, 100, 228);
        t.button_active = t.secondary_active;
        t.secondary_foreground = label;
        t.selection = blend(content, accent, if dark { 0.30 } else { 0.15 });
        t.list_active = blend(gray(dark, 42, 234), accent, if dark { 0.30 } else { 0.15 });
        t.list_active_border = accent;
        t.list_hover = gray(dark, 52, 226);
        t.caret = accent;
        t.ring = match dark {
            true => color([100, 175, 255]),
            false => color([0, 100, 220]),
        };
        t.tab_bar = content;
        t.tab = content;
        t.tab_active = gray(dark, 44, 255);
        t.tab_active_foreground = label;
        t.tab_foreground = label.opacity(0.7);
        t.popover = gray(dark, 44, 250);
        t.popover_foreground = label;
    });
}
