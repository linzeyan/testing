mod theme;
mod window;

fn main() {
    let ws = match apitool_core::store::open_workspace(None) {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("apitool: {e}");
            std::process::exit(1);
        }
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            window::open(ws, cx);
        });
}

#[cfg(test)]
mod tests;
