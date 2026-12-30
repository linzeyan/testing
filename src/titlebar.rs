//! The window without the system's title bar (Windows and Linux): its buttons at the end
//! of the tabs' row, and its edges, which resize it. What moves it is
//! `app::title_bar_drag`, as in the Mac's merged title bar.

use eframe::egui::{
    self, Align2, Color32, CursorIcon, Id, LayerId, Order, Rect, Sense, Stroke, ViewportCommand,
    pos2, vec2, viewport::ResizeDirection,
};

use crate::appearance::WINDOW_BUTTON as BUTTON;
use crate::i18n::t;

pub const BUTTONS: f32 = 3.0 * BUTTON;
/// How far in from an edge a press resizes the window.
const EDGE: f32 = 5.0;

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Minimize,
    Maximize,
    Close,
}

fn maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false))
}

fn fullscreen(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
}

/// Draws the window's buttons in its top corner, down to `bottom`, where the tabs' row
/// ends. Over an open dialog too, as the system's are: the window can still be moved,
/// minimized and closed. Last in the frame: `drag` moves the window from the row then.
pub fn buttons(ctx: &egui::Context, bottom: f32, drag: impl FnOnce(&mut egui::Ui, Rect)) {
    let window = ctx.content_rect();
    let row = Rect::from_min_max(window.min, pos2(window.right(), bottom));
    let own = row.with_min_x(row.right() - BUTTONS);
    let area = |id: &str, at: Rect| {
        egui::Area::new(Id::new(id))
            .order(Order::Tooltip)
            .fixed_pos(at.min)
            .constrain(false)
    };
    let dialog = !ctx.memory(|m| m.is_above_modal_layer(LayerId::background()));
    if dialog {
        let rest = row.with_max_x(own.left());
        area("title-bar-over-dialog", rest).show(ctx, |ui| {
            ui.set_min_size(rest.size());
            drag(ui, rest);
        });
    }
    let big = maximized(ctx);
    area("window-buttons", own).show(ctx, |ui| {
        ui.set_min_size(own.size());
        let all = [Button::Minimize, Button::Maximize, Button::Close];
        for (i, which) in all.into_iter().enumerate() {
            let min = own.min + vec2(i as f32 * BUTTON, 0.0);
            let rect = Rect::from_min_size(min, vec2(BUTTON, own.height()));
            button(ui, which, rect, big);
        }
    });
}

fn button(ui: &mut egui::Ui, which: Button, rect: Rect, maximized: bool) {
    // Maximized, it takes the pointer thrown into the corner; else the edge resizes.
    let mut target = rect;
    if !maximized {
        target.min.y += EDGE;
        if which == Button::Close {
            target.max.x -= EDGE;
        }
    }
    let (label, id) = match which {
        Button::Minimize => (t("Minimize"), "minimize"),
        Button::Maximize if maximized => (t("Restore"), "maximize"),
        Button::Maximize => (t("Maximize"), "maximize"),
        Button::Close => (t("Close window"), "close"),
    };
    let r = ui.interact(target, ui.id().with(id), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let visuals = ui.visuals();
    let (pointed, held) = (r.hovered() || r.has_focus(), r.is_pointer_button_down_on());
    let red = match held {
        true => Color32::from_rgb(200, 64, 49),
        false => Color32::from_rgb(196, 43, 28),
    };
    let fill = match which {
        Button::Close => red,
        _ if held => visuals.widgets.active.weak_bg_fill,
        _ => visuals.widgets.hovered.weak_bg_fill,
    };
    let ink = match which {
        Button::Close if pointed || held => Color32::WHITE,
        // As the system's: greyed while another window has the keys.
        _ if !pointed && !ui.input(|i| i.focused) => visuals.weak_text_color(),
        _ => visuals.text_color(),
    };
    if pointed || held {
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    glyph(ui, which, maximized, rect, ink);
    let command = match which {
        Button::Minimize => ViewportCommand::Minimized(true),
        Button::Maximize => ViewportCommand::Maximized(!maximized),
        Button::Close => ViewportCommand::Close,
    };
    if r.on_hover_text(label).clicked() {
        ui.ctx().send_viewport_cmd(command);
    }
}

/// The system's own pictures, a pixel wide at 100%, on whole pixels.
fn glyph(ui: &egui::Ui, which: Button, maximized: bool, rect: Rect, ink: Color32) {
    let px = 1.0 / ui.ctx().pixels_per_point();
    let line = (1.0 / px).round().max(1.0) * px;
    let stroke = Stroke::new(line, ink);
    let side = 10.0;
    let snap = |v: f32| (v / px).round() * px;
    let min = rect.center() - vec2(side, side) / 2.0;
    let at = Rect::from_min_size(pos2(snap(min.x), snap(min.y)), vec2(snap(side), snap(side)));
    let painter = ui.painter();
    let inside = egui::StrokeKind::Inside;
    match which {
        Button::Minimize => {
            let y = snap(at.center().y);
            let bar = Rect::from_min_size(pos2(at.left(), y), vec2(at.width(), line));
            painter.rect_filled(bar, 0.0, ink);
        }
        Button::Maximize if maximized => {
            let off = snap(2.0);
            let front = Rect::from_min_max(at.min + vec2(0.0, off), at.max - vec2(off, 0.0));
            painter.rect_stroke(front, 1.0, stroke, inside);
            // The one behind: its top and right sides.
            let top =
                Rect::from_min_max(at.min + vec2(off, 0.0), pos2(at.right(), at.top() + line));
            let right =
                Rect::from_min_max(pos2(at.right() - line, at.top()), at.max - vec2(0.0, off));
            painter.rect_filled(top, 0.0, ink);
            painter.rect_filled(right, 0.0, ink);
        }
        Button::Maximize => {
            painter.rect_stroke(at, 1.0, stroke, inside);
        }
        Button::Close => {
            painter.line_segment([at.left_top(), at.right_bottom()], stroke);
            painter.line_segment([at.right_top(), at.left_bottom()], stroke);
        }
    }
}

/// The window's edges and corners: a press there resizes it, as on a system's frame.
/// Nothing to take hold of while it fills the screen.
pub fn edges(ctx: &egui::Context) {
    use Align2 as At;
    use ResizeDirection as To;
    if maximized(ctx) || fullscreen(ctx) {
        return;
    }
    let window = ctx.content_rect();
    if cfg!(target_os = "linux") {
        let line = ctx.global_style().visuals.window_stroke;
        (ctx.layer_painter(LayerId::new(Order::Debug, Id::new("window-border")))).rect_stroke(
            window,
            0.0,
            line,
            egui::StrokeKind::Inside,
        );
    }
    // Larger, as a diagonal is harder to hit. The sides end where they begin: of two areas
    // over each other the one last pressed is in front.
    let corner = 2.0 * EDGE;
    let (w, h) = (
        window.width() - 2.0 * corner,
        window.height() - 2.0 * corner,
    );
    let sides = [
        (
            At::CENTER_TOP,
            vec2(w, EDGE),
            To::North,
            CursorIcon::ResizeNorth,
        ),
        (
            At::CENTER_BOTTOM,
            vec2(w, EDGE),
            To::South,
            CursorIcon::ResizeSouth,
        ),
        (
            At::LEFT_CENTER,
            vec2(EDGE, h),
            To::West,
            CursorIcon::ResizeWest,
        ),
        (
            At::RIGHT_CENTER,
            vec2(EDGE, h),
            To::East,
            CursorIcon::ResizeEast,
        ),
    ];
    let corners = [
        (At::LEFT_TOP, To::NorthWest, CursorIcon::ResizeNorthWest),
        (At::RIGHT_TOP, To::NorthEast, CursorIcon::ResizeNorthEast),
        (At::LEFT_BOTTOM, To::SouthWest, CursorIcon::ResizeSouthWest),
        (At::RIGHT_BOTTOM, To::SouthEast, CursorIcon::ResizeSouthEast),
    ];
    let along = |at: At, size: egui::Vec2| at.align_size_within_rect(size, window);
    let sides = sides.map(|(at, size, to, cursor)| (along(at, size), to, cursor));
    let corners = corners.map(|(at, to, cursor)| {
        let rect = along(at, vec2(corner, corner));
        (rect, to, cursor)
    });
    for (rect, to, cursor) in sides.into_iter().chain(corners) {
        egui::Area::new(Id::new("window-edge").with(format!("{to:?}")))
            .order(Order::Debug)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(ctx, |ui| {
                // Clicks too, though none does anything: a click-only widget beside the
                // edge would get them otherwise, and the nearest is the Close button.
                let r = ui.allocate_rect(rect, Sense::click_and_drag());
                let r = r.on_hover_and_drag_cursor(cursor);
                if r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(to));
                }
            });
    }
}
