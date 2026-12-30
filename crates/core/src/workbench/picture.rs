//! A response drawn as a picture: images decoded, an SVG or a PDF page rendered, as RGBA
//! pixels for the toolkit to upload.

use crate::i18n::t;

/// RGBA, row by row, `size` pixels; `premultiplied` alpha when drawn (SVG, PDF), straight
/// when decoded.
pub struct Pixels {
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
    pub premultiplied: bool,
}

/// PNG, JPEG, GIF (its first frame) and WebP, with the picture's own size. Bigger than
/// `side` pixels, it's scaled down to fit.
pub fn decode(bytes: &[u8], side: u32) -> Result<(Pixels, [u32; 2]), String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    // A few bytes can claim a huge picture: 64 MiB decoded is 4096 × 4096.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    let size = [img.width(), img.height()];
    let img = match size[0].max(size[1]) > side {
        true => img.thumbnail(side, side),
        false => img,
    };
    let rgba = img.into_rgba8();
    let pixels = Pixels {
        size: [rgba.width(), rgba.height()],
        rgba: rgba.into_raw(),
        premultiplied: false,
    };
    Ok((pixels, size))
}

/// An SVG drawn at `scale` pixels per unit, less if that would pass `side` pixels or 4096,
/// with its size in its own units.
// ponytail: drawn on the UI thread, as pictures are decoded; a huge SVG stalls a frame.
pub fn svg(svg: &str, scale: f32, side: u32) -> Result<(Pixels, [u32; 2]), String> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    // Reading the system's fonts costs time and memory; only text needs them.
    if svg.contains("<text") {
        std::sync::Arc::make_mut(&mut options.fontdb).load_system_fonts();
    }
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let side = (side as f32).min(4096.0);
    let scale = scale.min(side / w.max(h));
    let (pw, ph) = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or(t("it has no size"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let pixels = Pixels {
        size: [pw, ph],
        rgba: pixmap.take(),
        premultiplied: true,
    };
    Ok((pixels, [w.round() as u32, h.round() as u32]))
}

/// One page of a PDF, drawn as `svg` draws an SVG (on white, its size in points), and the
/// number of pages. A PDF is the server's: one hayro can't read must not take the app
/// down with it, so its panics end here as an error.
// ponytail: parsed again for each page turned, and drawn on the UI thread; a heavy page
// stalls a frame. Keep the parsed Pdf or draw on a thread if that shows.
pub fn pdf_page(
    bytes: &[u8],
    page: usize,
    scale: f32,
    side: u32,
) -> Result<(Pixels, [u32; 2], usize), String> {
    let draw = || {
        let pdf = hayro::hayro_syntax::Pdf::new(std::sync::Arc::new(bytes.to_vec())).map_err(
            |e| match e {
                hayro::hayro_syntax::LoadPdfError::Decryption(_) => t("it's encrypted").to_owned(),
                hayro::hayro_syntax::LoadPdfError::Invalid => t("not a PDF it can read").to_owned(),
            },
        )?;
        let pages = pdf.pages();
        let shown = pages.get(page).ok_or(t("it has no pages"))?;
        let (w, h) = shown.render_dimensions();
        let side = (side as f32).min(4096.0);
        let scale = scale.min(side / w.max(h));
        let settings = hayro::RenderSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            ..Default::default()
        };
        let cache = hayro::RenderCache::new();
        let pixmap = hayro::render(shown, &cache, &Default::default(), &settings);
        let pixels = Pixels {
            size: [pixmap.width() as u32, pixmap.height() as u32],
            rgba: pixmap.data_as_u8_slice().to_vec(),
            premultiplied: true,
        };
        Ok((pixels, [w.round() as u32, h.round() as u32], pages.len()))
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(draw))
        .unwrap_or_else(|_| Err(t("not a PDF it can read").into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fb20261230a: an SVG response is previewed by itself, and drawing it opened whatever
    /// path its `<image>` named.
    #[test]
    fn regression_fb20261230a_an_svg_response_opens_no_file() {
        const RED: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\
             <rect width='9' height='9' fill='red'/></svg>";
        let file = std::env::temp_dir().join(format!("fb20261230a-{}.svg", std::process::id()));
        std::fs::write(&file, RED).unwrap();
        let drawn = |body: &str| {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9">{body}</svg>"#
            );
            svg(&text, 1.0, 64).unwrap().0.rgba.iter().any(|b| *b > 0)
        };
        let image = |href: &str| drawn(&format!(r#"<image width="9" height="9" href="{href}"/>"#));
        let path = file.to_str().unwrap();
        let by_image = image(path);
        let by_filter = drawn(&format!(
            r##"<filter id="f"><feImage href="{path}"/></filter>
                <rect width="9" height="9" filter="url(#f)"/>"##
        ));
        std::fs::remove_file(&file).unwrap();
        assert!(
            !by_image && !by_filter,
            "drawn from a file on disk: by image {by_image}, by filter {by_filter}"
        );
        assert!(
            image(&format!("data:image/svg+xml,{}", RED.replace('<', "&lt;"))),
            "a picture inside the SVG is gone"
        );
    }
}
