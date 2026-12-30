#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

mod auth;
mod body;
mod capture;
mod chrome;
mod code;
mod cookies;
mod dialog;
mod docs_tab;
mod env;
mod find;
mod folder;
mod graphql;
mod history;
mod import;
mod kv;
mod load;
mod preview;
mod protocols;
mod req_settings;
mod request;
mod response;
mod rows;
mod runner;
mod scripts;
mod settings;
mod sidebar;
mod stream;
mod switcher;
mod theme;
mod tree_menu;
mod varfield;
mod window;

gpui_kit::assets::icon_assets!(
    Extra,
    [
        ArrowUpDown,
        Bookmark,
        Braces,
        Copy,
        CopyPlus,
        Download,
        Ellipsis,
        ExternalLink,
        FilePlus,
        FolderPlus,
        GripVertical,
        Layers,
        LayersPlus,
        PanelLeft,
        Pencil,
        Play,
        RotateCcwClock,
        Server,
        Settings,
        TextWrap,
        Trash,
        Undo2,
        Upload,
        Settings,
        RefreshCw,
        Hourglass,
        Globe,
        PanelBottom,
        Columns2,
        CircleArrowUp,
        Import,
        ArrowLeftRight,
        Zap,
        Radio,
        Send,
        Rss,
        Waypoints,
        SquareFunction,
        WandSparkles,
        Minimize2,
        X
    ]
);

/// The component icons, and the few more the window uses.
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match Extra.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(Extra.list(path)?);
        all.sort();
        all.dedup();
        Ok(all)
    }
}

fn main() {
    let ws = match apitool_core::store::open_workspace(None) {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("apitool: {e}");
            std::process::exit(1);
        }
    };
    gpui_kit::application().with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        window::open(ws, cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests;
