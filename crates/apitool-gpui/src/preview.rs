use std::sync::Arc;

use apitool_core::i18n::{t, tf};
use apitool_core::workbench::picture::{self, Pixels};
use apitool_core::workbench::response::external_type;
use apitool_core::workbench::tabs::RespTab;
use apitool_core::workbench::text::human_size;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::{View, named, steady, view_mut};
use crate::window::ApiWindow;

/// The most pixels a side of a preview gets: GPUI keeps pictures in a texture atlas.
const SIDE: u32 = 4096;

/// GPUI draws BGRA, straight alpha.
fn render_image(p: Pixels) -> Arc<RenderImage> {
    let mut bytes = p.rgba;
    for pixel in bytes.as_chunks_mut::<4>().0 {
        match p.premultiplied {
            true => swap_rgba_pa_to_bgra(pixel),
            false => pixel.swap(0, 2),
        }
    }
    let buffer = image::RgbaImage::from_raw(p.size[0], p.size[1], bytes).expect("4 bytes a pixel");
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

impl ApiWindow {
    /// Draws the picture a body or an SVG in Preview shows, once.
    pub(crate) fn sync_preview(&mut self, window: &mut Window) {
        let scale = window.scale_factor();
        let tab = self.wb.resp_tab;
        let Some(v) = view_mut(&mut self.wb) else {
            return;
        };
        if tab != RespTab::Body || !(v.head.bytes.is_some() || v.preview) || v.image.is_some() {
            return;
        }
        let pdf = external_type(&v.head) == Some("pdf");
        let drawn = match &v.head.bytes {
            Some(bytes) if pdf => picture::pdf_page(bytes, v.page, scale, SIDE)
                .map(|(p, size, pages)| (p, size, Some(pages))),
            Some(bytes) => picture::decode(bytes, SIDE).map(|(p, size)| (p, size, None)),
            None => picture::svg(v.raw(), scale, SIDE).map(|(p, size)| (p, size, None)),
        };
        v.image = Some(drawn.map(|(p, size, pages)| {
            if let Some(pages) = pages {
                v.pages = pages;
            }
            (render_image(p), size)
        }));
    }

    fn turn_page(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = view_mut(&mut self.wb) {
            v.page = match next {
                true => (v.page + 1).min(v.pages.saturating_sub(1)),
                false => v.page.saturating_sub(1),
            };
            v.image = None;
        }
        self.sync(window, cx);
        cx.notify();
    }

    /// A body that isn't text, or an SVG in Preview: shown when it's a picture, else only
    /// its size and a way to keep it.
    pub(crate) fn picture(&self, v: &View, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let pages = (v.pages > 1).then(|| {
            let (page, pages) = (v.page, v.pages);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("page-prev")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronLeft)
                        .tooltip(t("Previous page"))
                        .disabled(page == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(false, w, cx))),
                )
                .child({
                    let label = tf("Page {} of {}", &[&(page + 1), &pages]);
                    steady(&[&tf("Page {} of {}", &[&pages, &pages])])
                        .child(named("page-label", label))
                })
                .child(
                    Button::new("page-next")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronRight)
                        .tooltip(t("Next page"))
                        .disabled(page + 1 >= pages)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(true, w, cx))),
                )
        });
        let shown = match &v.image {
            Some(Ok((image, [w, h]))) => {
                let size = format!("{w} × {h}");
                // An SVG or a PDF page is a page: drawn on white, as a browser shows it.
                let page = v.head.bytes.is_none() || external_type(&v.head) == Some("pdf");
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(named("picture-size", size).text_color(muted))
                    .child(
                        img(image.clone())
                            .w(px(*w as f32))
                            .h(px(*h as f32))
                            .max_w_full()
                            .max_h_full()
                            .object_fit(ObjectFit::Contain)
                            .when(page, |i| i.bg(gpui_kit::white())),
                    )
            }
            Some(Err(e)) if v.head.bytes.is_none() => {
                let note = tf("This SVG can't be drawn ({}). Raw shows its text.", &[&e]);
                div().child(named("picture-error", note).text_color(muted))
            }
            Some(Err(e)) => {
                let note = tf(
                    "{} of binary data, not shown ({}).",
                    &[&human_size(v.raw_size), &e],
                );
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_2()
                    .child(named("picture-error", note).text_color(muted))
                    // A button that says it, rather than a note pointing at one in the bar.
                    .child(
                        Button::new("resp-save-binary")
                            .small()
                            .label(t("Save to file…"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.wb.ask_save_body();
                                this.sync(w, cx);
                                cx.notify();
                            })),
                    )
            }
            None => div(),
        };
        div()
            .size_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .children(pages)
            .child(shown)
            .into_any_element()
    }
}
