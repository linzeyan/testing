use std::rc::Rc;

use gpui_kit::*;

/// How many rows past the edges of the view are still built: Tab has a next field.
const ROWS_AHEAD: f32 = 4.;

type Build = dyn Fn(usize, &mut Window, &mut App) -> AnyElement;

/// A column of rows as tall as the first, in a page that scrolls with other things on it:
/// only the rows in view are built each frame, where `uniform_list` would need a scroll of
/// its own.
pub(crate) struct RowsInView {
    count: usize,
    gap: Rems,
    /// Built wherever it is: the row being typed in.
    keep: Option<usize>,
    build: Rc<Build>,
}

pub(crate) fn rows_in_view(
    count: usize,
    gap: Rems,
    build: impl Fn(usize, &mut Window, &mut App) -> AnyElement + 'static,
) -> RowsInView {
    RowsInView {
        count,
        gap,
        keep: None,
        build: Rc::new(build),
    }
}

impl RowsInView {
    pub(crate) fn keep(mut self, row: Option<usize>) -> Self {
        self.keep = row;
        self
    }
}

impl Element for RowsInView {
    /// A row's height.
    type RequestLayoutState = Pixels;
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Pixels) {
        let height = match self.count {
            0 => px(0.),
            _ => {
                let mut first = (self.build)(0, window, cx);
                let room = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
                first.layout_as_root(room, window, cx).height
            }
        };
        let gap = self.gap.to_pixels(window.rem_size());
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height =
            (height * self.count as f32 + gap * self.count.saturating_sub(1) as f32).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), height)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        height: &mut Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let step = *height + self.gap.to_pixels(window.rem_size());
        if self.count == 0 || step <= px(0.) {
            return Vec::new();
        }
        let view = window.content_mask().bounds;
        let row_at = |y: Pixels| (y - bounds.top()) / step;
        let first = (row_at(view.top()) - ROWS_AHEAD).max(0.) as usize;
        let end = (row_at(view.bottom()) + ROWS_AHEAD).max(0.).ceil() as usize;
        let shown = first.min(self.count)..end.min(self.count);
        let kept = (self.keep).filter(|row| *row < self.count && !shown.contains(row));
        let room = size(
            AvailableSpace::Definite(bounds.size.width),
            AvailableSpace::Definite(*height),
        );
        (shown.chain(kept))
            .map(|row| {
                let line = (self.build)(row, window, cx);
                let mut line = div().w(bounds.size.width).child(line).into_any_element();
                line.layout_as_root(room, window, cx);
                let at = bounds.origin + point(px(0.), step * row as f32);
                line.prepaint_at(at, window, cx);
                line
            })
            .collect()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Pixels,
        lines: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for line in lines {
            line.paint(window, cx);
        }
    }
}
