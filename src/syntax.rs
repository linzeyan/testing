//! Colours for code: request bodies, the GraphQL query, scripts and generated snippets, from
//! the spans `workbench::syntax` finds.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use crate::workbench::syntax::{Kind, Lang, tokens};
use eframe::egui;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontId, Galley, TextBuffer, TextStyle, Ui, Visuals};

/// Readable on both themes; JSON's colours as VS Code's.
pub fn color(kind: Kind, visuals: &Visuals) -> Color32 {
    let rgb = |dark: (u8, u8, u8), light: (u8, u8, u8)| {
        let (r, g, b) = if visuals.dark_mode { dark } else { light };
        Color32::from_rgb(r, g, b)
    };
    match kind {
        Kind::Key => rgb((156, 210, 254), (4, 81, 165)),
        Kind::Str => rgb((206, 145, 120), (163, 21, 21)),
        Kind::Num => rgb((181, 206, 168), (9, 134, 88)),
        Kind::Lit => rgb((86, 156, 214), (0, 0, 255)),
        Kind::Keyword => rgb((197, 134, 192), (175, 0, 219)),
        Kind::Comment => rgb((106, 153, 85), (0, 128, 0)),
        Kind::Punct => visuals.weak_text_color(),
    }
}

/// Colours `lang`'s tokens into `colors`, one per byte of `text`. A colour per byte lets
/// the `{{var}}` colours go on top without splitting spans; at `MAX_EDIT` it's 512 KB.
pub fn paint(colors: &mut [Color32], text: &str, lang: Lang, visuals: &Visuals) {
    for (r, kind) in tokens(text, lang) {
        colors[r].fill(color(kind, visuals));
    }
}

/// `text` in `font`, a section per run of one colour. Runs change colour only at span
/// edges, which are char boundaries.
pub fn job(text: &str, colors: &[Color32], font: &FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    if text.is_empty() {
        // An empty field still needs a section: it sets the height of the cursor's row.
        job.append(
            "",
            0.0,
            TextFormat::simple(font.clone(), Color32::PLACEHOLDER),
        );
    }
    let mut start = 0;
    for end in 1..=text.len() {
        if end == text.len() || colors[end] != colors[start] {
            let format = TextFormat::simple(font.clone(), colors[start]);
            job.append(&text[start..end], 0.0, format);
            start = end;
        }
    }
    job
}

/// A layouter for a `TextEdit` of code with no `{{vars}}` in it: scripts, snippets.
pub fn layouter(lang: Option<Lang>) -> impl FnMut(&Ui, &dyn TextBuffer, f32) -> Arc<Galley> {
    move |ui, buf, wrap_width| {
        let text = buf.as_str();
        let font = TextStyle::Monospace.resolve(ui.style());
        let key = (text, lang, &font, wrap_width.to_bits(), looks(ui.visuals()));
        cached(ui, key, || {
            let mut colors = vec![ui.visuals().text_color(); text.len()];
            if let Some(lang) = lang {
                paint(&mut colors, text, lang, ui.visuals());
            }
            let mut job = job(text, &colors, &font);
            job.wrap.max_width = wrap_width;
            job
        })
    }
}

/// What of the visuals `color` reads, for a cache key.
pub fn looks(visuals: &Visuals) -> (bool, Color32, Color32) {
    (
        visuals.dark_mode,
        visuals.text_color(),
        visuals.weak_text_color(),
    )
}

/// The galley of a coloured text, by a key that stands for everything the job is made
/// from. egui keeps a galley from frame to frame too, but finding it hashes the whole job,
/// every coloured span of it, and the job had to be coloured first: 2.3 ms of each frame
/// for a 112 KB JSON body (1.1 colouring, 1.2 finding), every frame the pointer moves
/// (`pointer_sweep_cost`, release build on an M-series Mac). Hashing the key is ~5 µs.
pub fn cached(ui: &Ui, key: impl Hash, build: impl FnOnce() -> LayoutJob) -> Arc<Galley> {
    // A galley points into the font atlas, which egui rebuilds when it fills up or the
    // fonts change: a galley from before would draw the wrong glyphs. Every new atlas
    // (and every glyph added) moves the fill ratio, so it goes in the key, as does the
    // scale the glyphs were rasterised for.
    let ctx = ui.ctx();
    let key = |ui: &Ui| {
        let atlas = ui.ctx().fonts(|f| f.font_atlas_fill_ratio()).to_bits();
        egui::util::hash((&key, atlas, ui.ctx().pixels_per_point().to_bits()))
    };
    let before = key(ui);
    if let Some(galley) = ctx.memory_mut(|m| m.caches.cache::<Galleys>().get(before)) {
        return galley;
    }
    let galley = ui.painter().layout_job(build());
    // Laying it out may have added glyphs: kept under the key the next frame will ask with.
    let after = key(ui);
    ctx.memory_mut(|m| m.caches.cache::<Galleys>().put(after, galley.clone()));
    galley
}

/// `cached`'s store. Like egui's own caches, a galley not asked for in a frame is dropped
/// at the start of the next: one held for a closed tab's 100 KB body is megabytes.
#[derive(Default)]
struct Galleys {
    frame: u32,
    by_key: HashMap<u64, (u32, Arc<Galley>)>,
}

impl Galleys {
    fn get(&mut self, key: u64) -> Option<Arc<Galley>> {
        let (used, galley) = self.by_key.get_mut(&key)?;
        *used = self.frame;
        Some(galley.clone())
    }

    fn put(&mut self, key: u64, galley: Arc<Galley>) {
        self.by_key.insert(key, (self.frame, galley));
    }
}

impl egui::cache::CacheTrait for Galleys {
    fn update(&mut self) {
        let frame = self.frame;
        self.by_key.retain(|_, (used, _)| *used == frame);
        self.frame = frame.wrapping_add(1);
    }

    fn len(&self) -> usize {
        self.by_key.len()
    }
}
