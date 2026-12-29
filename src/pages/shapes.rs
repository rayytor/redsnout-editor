//! Drawing shapes on the page (a rectangle, an ellipse, a line) and changing the line and fill
//! of the selected ones. A shape lies in front of everything else; once drawn it is an object,
//! picked, moved, resized and deleted by the object tool.

use super::*;
use pdfcraft_engine::{ObjectKind, ObjectTarget, PageShape, ShapeFill, ShapeKind};

/// The size a shape gets from a click without a drag, in points.
const DEFAULT_SIZE: f64 = 100.0;
/// A rectangle or an ellipse is at least this wide and tall: one with no area cannot be drawn.
const LEAST_SIDE: f64 = 1.0;
/// A press let go this near to where it began (points) is a click.
const CLICK: f64 = 2.0;

/// What is being drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeTool {
    Rectangle,
    Ellipse,
    Line,
}

impl ShapeTool {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rect" => Some(Self::Rectangle),
            "ellipse" => Some(Self::Ellipse),
            "line" => Some(Self::Line),
            _ => None,
        }
    }
}

/// The line and fill a shape is drawn with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeStyle {
    pub line: [f64; 3],
    /// In points; 0 is no line.
    pub width: f64,
    pub fill: Option<[f64; 3]>,
}

impl Default for ShapeStyle {
    fn default() -> Self {
        Self {
            line: [0.0; 3],
            width: 1.0,
            fill: None,
        }
    }
}

impl ShapeStyle {
    /// The style as a new shape of this kind takes it: a shape that would not be seen (a line
    /// without a line, a box with neither line nor fill) gets a line of 1 point.
    fn for_new(mut self, tool: ShapeTool) -> Self {
        if tool == ShapeTool::Line {
            self.fill = None;
        }
        if self.width <= 0.0 && self.fill.is_none() {
            self.width = 1.0;
        }
        self
    }

    fn take(&mut self, change: ShapeChange) {
        match change {
            ShapeChange::Line(colour) => {
                self.line = colour;
                if self.width <= 0.0 {
                    self.width = 1.0;
                }
            }
            ShapeChange::Width(width) => self.width = width,
            ShapeChange::Fill(fill) => self.fill = fill,
        }
    }
}

/// One change to the look of the selected shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeChange {
    Line([f64; 3]),
    /// In points; 0 takes the line away.
    Width(f64),
    Fill(Option<[f64; 3]>),
}

/// What the formatting row shows of the selected shapes: the first one's look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapeInfo {
    pub line: Option<[f64; 3]>,
    /// In points; 0 is no line.
    pub width: f64,
    pub fill: Option<[f64; 3]>,
    /// Only lines are selected: they cannot be filled or lose their line.
    pub only_lines: bool,
}

/// A shape being drawn with the pointer, in points on the page as shown (y down).
#[derive(Clone, Copy, Debug)]
pub(super) struct ShapeDrag {
    page: usize,
    start: (f64, f64),
    end: (f64, f64),
    moved: bool,
    /// Escape was pressed: what is left of the drag does nothing.
    cancelled: bool,
}

/// Where the drag's end is taken to be. Held with Shift, a rectangle is a square, an ellipse a
/// circle and a line stands at a multiple of 45 degrees.
fn constrained(tool: ShapeTool, start: (f64, f64), end: (f64, f64), shift: bool) -> (f64, f64) {
    if !shift {
        return end;
    }
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    if tool == ShapeTool::Line {
        let step = std::f64::consts::FRAC_PI_4;
        let eighth = (dy.atan2(dx) / step).round();
        let angle = eighth * step;
        let (sin, cos) = angle.sin_cos();
        // As far along that direction as the pointer is.
        let along = dx * cos + dy * sin;
        let clean = |v: f64| if v.abs() < 1e-9 { 0.0 } else { v };
        (start.0 + clean(along * cos), start.1 + clean(along * sin))
    } else {
        let side = dx.abs().max(dy.abs());
        (start.0 + side.copysign(dx), start.1 + side.copysign(dy))
    }
}

/// `end` pulled back towards `start` until it is on a page of this size: the shape keeps its
/// proportions and its direction.
fn on_page(start: (f64, f64), end: (f64, f64), page: (f64, f64)) -> (f64, f64) {
    let room = |from: f64, to: f64, size: f64| {
        if to > size {
            (size - from) / (to - from)
        } else if to < 0.0 {
            from / (from - to)
        } else {
            1.0
        }
    };
    let k = room(start.0, end.0, page.0)
        .min(room(start.1, end.1, page.1))
        .clamp(0.0, 1.0);
    (
        start.0 + (end.0 - start.0) * k,
        start.1 + (end.1 - start.1) * k,
    )
}

/// The two corners (or ends) of the shape a click places: it starts where the click was, and is
/// moved back where the page ends before it does.
fn default_ends(tool: ShapeTool, at: (f64, f64), page: (f64, f64)) -> ((f64, f64), (f64, f64)) {
    let width = DEFAULT_SIZE.min(page.0);
    let height = if tool == ShapeTool::Line {
        0.0
    } else {
        DEFAULT_SIZE.min(page.1)
    };
    let x = at.0.min(page.0 - width).max(0.0);
    let y = at.1.min(page.1 - height).max(0.0);
    ((x, y), (x + width, y + height))
}

/// The shape from `start` to `end` (as shown, y down) as the engine has it: in its display
/// space, y up from the bottom of a page `height` points tall.
fn geometry(tool: ShapeTool, start: (f64, f64), end: (f64, f64), height: f64) -> ShapeKind {
    if tool == ShapeTool::Line {
        return ShapeKind::Line {
            start: [start.0, height - start.1],
            end: [end.0, height - end.1],
        };
    }
    let mut r = pictures::normalized([start.0, start.1, end.0, end.1]);
    r[2] = r[2].max(r[0] + LEAST_SIDE);
    r[3] = r[3].max(r[1] + LEAST_SIDE);
    let rect = view_to_display(r, height);
    if tool == ShapeTool::Ellipse {
        ShapeKind::Ellipse { rect }
    } else {
        ShapeKind::Rectangle { rect }
    }
}

fn shape_of(kind: ShapeKind, style: ShapeStyle) -> PageShape {
    PageShape {
        kind,
        stroke_color: (style.width > 0.0).then_some(style.line),
        stroke_width: if style.width > 0.0 { style.width } else { 1.0 },
        fill: style.fill.map_or(ShapeFill::None, ShapeFill::Solid),
        ..PageShape::default()
    }
}

/// `shape` with one change to its look, or why it cannot have it. `last` gives the colour of a
/// line that comes back.
fn changed(shape: &PageShape, change: ShapeChange, last: ShapeStyle) -> Result<PageShape, String> {
    let line = matches!(shape.kind, ShapeKind::Line { .. });
    let mut new = shape.clone();
    match change {
        ShapeChange::Line(colour) => {
            new.stroke_color = Some(colour);
            if new.stroke_width <= 0.0 {
                new.stroke_width = 1.0;
            }
        }
        ShapeChange::Width(width) if width <= 0.0 => new.stroke_color = None,
        ShapeChange::Width(width) => {
            new.stroke_width = width;
            new.stroke_color.get_or_insert(last.line);
        }
        // A line has no inside.
        ShapeChange::Fill(_) if line => return Ok(new),
        ShapeChange::Fill(fill) => new.fill = fill.map_or(ShapeFill::None, ShapeFill::Solid),
    }
    let stroked = new.stroke_color.is_some() && new.stroke_width > 0.0;
    if !stroked && (line || new.fill == ShapeFill::None) {
        return Err("A shape needs a line or a fill, or it could not be seen.".to_owned());
    }
    Ok(new)
}

impl PageView {
    pub fn shape_tool(&self) -> Option<ShapeTool> {
        self.shape_tool.get()
    }

    /// The pointer becomes a cross: the next drag on a page draws this shape.
    pub fn set_shape_tool(&self, tool: ShapeTool) {
        self.set_object_mode(false);
        self.set_add_text_mode(false);
        self.stop_editing();
        self.clear_picture();
        self.shape_tool.set(Some(tool));
        self.changed();
    }

    /// Ends the drawing tool, and a shape half drawn with it. Gives whether it was on.
    pub(super) fn cancel_shape_tool(&self) -> bool {
        if let Some(mut drag) = self.shape_drag.get() {
            drag.cancelled = true;
            self.shape_drag.set(Some(drag));
            self.redraw_page_marks(drag.page);
        }
        let was_on = self.shape_tool.take().is_some();
        if was_on {
            if let Some(doc) = self.doc.borrow().as_ref() {
                for page in &doc.pages {
                    page.overlay.set_cursor_from_name(None);
                }
            }
            self.changed();
        }
        was_on
    }

    /// A press on page `index` at (px, py) points while a shape is to be drawn.
    pub(super) fn press_shape(&self, index: usize, px: f64, py: f64) {
        let Some(size) = self.page_size_pt(index) else {
            return;
        };
        let at = (px.clamp(0.0, size.0), py.clamp(0.0, size.1));
        self.shape_drag.set(Some(ShapeDrag {
            page: index,
            start: at,
            end: at,
            moved: false,
            cancelled: false,
        }));
    }

    /// The pointer moved with the button down. Gives whether a shape drag took it.
    pub(super) fn drag_shape(&self, index: usize, px: f64, py: f64, shift: bool) -> bool {
        let Some(mut drag) = self.shape_drag.get() else {
            return false;
        };
        let (Some(tool), Some(size), false) = (
            self.shape_tool.get(),
            self.page_size_pt(index),
            drag.cancelled,
        ) else {
            return true;
        };
        if drag.page == index {
            let end = constrained(tool, drag.start, (px, py), shift);
            drag.end = on_page(drag.start, end, size);
            drag.moved = true;
            self.shape_drag.set(Some(drag));
            self.redraw_page_marks(index);
        }
        true
    }

    /// The button was let go: the shape drawn goes on the page. Gives whether there was one.
    pub(super) fn finish_shape_drag(&self) -> bool {
        let Some(drag) = self.shape_drag.take() else {
            return false;
        };
        self.redraw_page_marks(drag.page);
        let (Some(tool), Some(size), false) = (
            self.shape_tool.get(),
            self.page_size_pt(drag.page),
            drag.cancelled,
        ) else {
            return true;
        };
        let far = (drag.end.0 - drag.start.0).hypot(drag.end.1 - drag.start.1);
        let (start, end) = if drag.moved && far >= CLICK {
            (drag.start, drag.end)
        } else {
            default_ends(tool, drag.start, size)
        };
        self.add_shape(drag.page, tool, start, end);
        true
    }

    /// Draws a shape on page `page` from `start` to `end` (points as shown, y down), as one
    /// step, and selects it.
    pub fn add_shape(&self, page: usize, tool: ShapeTool, start: (f64, f64), end: (f64, f64)) {
        let Some((_, height)) = self.page_size_pt(page) else {
            return;
        };
        if !self.may_change() {
            return;
        }
        self.cancel_shape_tool();
        self.flush_draft();
        self.set_object_mode(false);
        self.stop_editing();
        self.clear_picture();
        let style = self.shape_style.get().for_new(tool);
        let shape = shape_of(geometry(tool, start, end, height), style);
        if !self.apply_pictures_edit(&[page], Edit::AddShape { page, shape }) {
            return;
        }
        self.set_object_mode(true);
        self.objects.page.set(page);
        let items = self.read_objects(page);
        // The new one is the last of the page's added items.
        let newest = items
            .iter()
            .filter(|i| i.target.kind == ObjectKind::Added)
            .map(|i| i.target)
            .max_by_key(|t| t.index);
        *self.objects.items.borrow_mut() = items;
        *self.objects.chosen.borrow_mut() = newest.into_iter().collect();
        self.show_objects();
    }

    fn page_size_pt(&self, index: usize) -> Option<(f64, f64)> {
        self.doc
            .borrow()
            .as_ref()?
            .pages
            .get(index)
            .map(|p| (p.width_pt, p.height_pt))
    }

    /// The selected objects when all of them are shapes drawn in Redsnout Editor.
    fn chosen_shapes(&self) -> Vec<(ObjectTarget, PageShape)> {
        let items = self.chosen_items();
        let page = self.objects.page.get();
        let shapes: Vec<_> = items
            .iter()
            .filter_map(|i| self.added_shape(page, i).map(|s| (i.target, s)))
            .collect();
        if shapes.len() == items.len() {
            shapes
        } else {
            Vec::new()
        }
    }

    pub fn shape_info(&self) -> Option<ShapeInfo> {
        if !self.object_mode() {
            return None;
        }
        let shapes = self.chosen_shapes();
        let is_line = |s: &PageShape| matches!(s.kind, ShapeKind::Line { .. });
        let only_lines = shapes.iter().all(|(_, s)| is_line(s));
        // The fill shown is that of the first that can have one.
        let filled = shapes.iter().find(|(_, s)| !is_line(s));
        let (_, first) = shapes.first()?;
        let line = first.stroke_color.filter(|_| first.stroke_width > 0.0);
        Some(ShapeInfo {
            line,
            width: line.map_or(0.0, |_| first.stroke_width),
            fill: filled.and_then(|(_, s)| match s.fill {
                ShapeFill::Solid(c) => Some(c),
                _ => None,
            }),
            only_lines,
        })
    }

    /// Changes the look of the selected shapes, as one step, and keeps it for the next shape.
    pub fn set_shape_style(&self, changes: &[ShapeChange]) {
        let shapes = self.chosen_shapes();
        if shapes.is_empty() {
            return;
        }
        let page = self.objects.page.get();
        let last = self.shape_style.get();
        let mut edits = Vec::new();
        for (target, shape) in &shapes {
            let mut new = shape.clone();
            for change in changes {
                new = match changed(&new, *change, last) {
                    Ok(new) => new,
                    Err(why) => return self.report(&why),
                };
            }
            if new != *shape {
                edits.push(Edit::UpdateShape {
                    page,
                    index: target.index,
                    shape: new,
                });
            }
        }
        let mut style = last;
        for change in changes {
            style.take(*change);
        }
        self.shape_style.set(style);
        let edit = match edits.len() {
            0 => return,
            1 => edits.remove(0),
            _ => Edit::Batch {
                label: "Edit shapes".into(),
                edits,
            },
        };
        let chosen = self.objects.chosen.borrow().clone();
        if self.apply_pictures_edit(&[page], edit) {
            // A change of look moves nothing in the page's list: the same ones stay selected.
            let items = self.read_objects(page);
            *self.objects.items.borrow_mut() = items;
            *self.objects.chosen.borrow_mut() = chosen;
            self.show_objects();
        }
    }

    /// The shape being drawn, as it would be.
    pub(super) fn draw_shape_drag(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let Some(drag) = self
            .shape_drag
            .get()
            .filter(|d| d.page == index && d.moved && !d.cancelled)
        else {
            return;
        };
        let Some(tool) = self.shape_tool.get() else {
            return;
        };
        let s = f64::from(area.width()) / width_pt;
        let style = self.shape_style.get().for_new(tool);
        let (start, end) = (drag.start, drag.end);
        let _ = cr.save();
        match tool {
            ShapeTool::Line => {
                cr.move_to(start.0 * s, start.1 * s);
                cr.line_to(end.0 * s, end.1 * s);
            }
            ShapeTool::Rectangle => {
                let [x0, y0, x1, y1] =
                    pictures::normalized([start.0, start.1, end.0, end.1]).map(|v| v * s);
                cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            }
            ShapeTool::Ellipse => {
                let [x0, y0, x1, y1] =
                    pictures::normalized([start.0, start.1, end.0, end.1]).map(|v| v * s);
                let _ = cr.save();
                cr.translate((x0 + x1) / 2.0, (y0 + y1) / 2.0);
                cr.scale(((x1 - x0) / 2.0).max(0.5), ((y1 - y0) / 2.0).max(0.5));
                cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                let _ = cr.restore();
            }
        }
        if let Some([r, g, b]) = style.fill {
            cr.set_source_rgb(r, g, b);
            let _ = cr.fill_preserve();
        }
        if style.width > 0.0 {
            let [r, g, b] = style.line;
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(style.width * s);
            let _ = cr.stroke();
        }
        cr.new_path();
        let _ = cr.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
    }

    #[test]
    fn shift_makes_squares_and_lines_at_45_degrees() {
        let rect = ShapeTool::Rectangle;
        assert_eq!(
            constrained(rect, (10.0, 10.0), (50.0, 30.0), false),
            (50.0, 30.0)
        );
        assert_eq!(
            constrained(rect, (10.0, 10.0), (50.0, 30.0), true),
            (50.0, 50.0)
        );
        assert_eq!(
            constrained(ShapeTool::Ellipse, (100.0, 100.0), (90.0, 40.0), true),
            (40.0, 40.0)
        );
        let line = ShapeTool::Line;
        assert!(near(
            constrained(line, (0.0, 0.0), (100.0, 8.0), true),
            (100.0, 0.0)
        ));
        assert!(near(
            constrained(line, (0.0, 0.0), (-5.0, -80.0), true),
            (0.0, -80.0)
        ));
        assert!(near(
            constrained(line, (0.0, 0.0), (60.0, 40.0), true),
            (50.0, 50.0)
        ));
    }

    #[test]
    fn a_shape_stays_on_its_page() {
        let page = (200.0, 300.0);
        // A square that would leave the page shrinks, and stays a square.
        assert!(near(
            on_page((150.0, 100.0), (250.0, 200.0), page),
            (200.0, 150.0)
        ));
        assert!(near(
            on_page((20.0, 20.0), (-20.0, 60.0), page),
            (0.0, 40.0)
        ));
        assert_eq!(on_page((20.0, 20.0), (50.0, 60.0), page), (50.0, 60.0));
        assert_eq!(
            default_ends(ShapeTool::Rectangle, (10.0, 20.0), page),
            ((10.0, 20.0), (110.0, 120.0))
        );
        assert_eq!(
            default_ends(ShapeTool::Ellipse, (190.0, 290.0), page),
            ((100.0, 200.0), (200.0, 300.0))
        );
        assert_eq!(
            default_ends(ShapeTool::Line, (50.0, 300.0), page),
            ((50.0, 300.0), (150.0, 300.0))
        );
    }

    #[test]
    fn points_on_the_page_as_shown_are_turned_upside_down_for_the_engine() {
        assert_eq!(
            geometry(ShapeTool::Rectangle, (50.0, 80.0), (10.0, 20.0), 800.0),
            ShapeKind::Rectangle {
                rect: [10.0, 720.0, 50.0, 780.0]
            }
        );
        assert_eq!(
            geometry(ShapeTool::Line, (10.0, 20.0), (50.0, 80.0), 800.0),
            ShapeKind::Line {
                start: [10.0, 780.0],
                end: [50.0, 720.0]
            }
        );
        // A drag straight down still gives a box with an area.
        assert_eq!(
            geometry(ShapeTool::Ellipse, (10.0, 20.0), (10.0, 80.0), 800.0),
            ShapeKind::Ellipse {
                rect: [10.0, 720.0, 11.0, 780.0]
            }
        );
    }

    #[test]
    fn a_shape_always_keeps_a_line_or_a_fill() {
        let last = ShapeStyle::default();
        let style = ShapeStyle { width: 0.0, ..last };
        assert_eq!(style.for_new(ShapeTool::Rectangle).width, 1.0);
        let filled = ShapeStyle {
            fill: Some([1.0, 0.0, 0.0]),
            ..style
        };
        assert_eq!(filled.for_new(ShapeTool::Ellipse).width, 0.0);
        let line = filled.for_new(ShapeTool::Line);
        assert_eq!((line.width, line.fill), (1.0, None));

        let square = shape_of(
            geometry(ShapeTool::Rectangle, (0.0, 0.0), (10.0, 10.0), 100.0),
            last,
        );
        assert!(changed(&square, ShapeChange::Width(0.0), last).is_err());
        let red = changed(&square, ShapeChange::Fill(Some([1.0, 0.0, 0.0])), last).unwrap();
        let bare = changed(&red, ShapeChange::Width(0.0), last).unwrap();
        assert_eq!(bare.stroke_color, None);
        assert!(changed(&bare, ShapeChange::Fill(None), last).is_err());
        let back = changed(&bare, ShapeChange::Width(3.0), last).unwrap();
        assert_eq!(
            (back.stroke_color, back.stroke_width),
            (Some([0.0; 3]), 3.0)
        );
    }
}
