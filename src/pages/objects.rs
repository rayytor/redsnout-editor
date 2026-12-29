//! The object tool: paragraphs, pictures and shapes are picked on the page as whole things,
//! one or several together, and moved, resized, turned, lined up and arranged. The sums are in
//! [`crate::canvas`]; this file connects them to the page on screen and to the engine.

use super::*;
use crate::canvas::{
    self, AlignKind, CenterPageKind, DistributeKind, GridConfig, GuideLine, Handle, MatchSizeKind,
    ObjectFilter, PageGuides,
};
use crate::pictures::Rect;
use pdfcraft_engine::{
    AddedContent, ArrangeOrder, BlockStyle, EditableObject, ImageEdit, ObjectClipboard, ObjectKind,
    ObjectTarget,
};
use std::collections::BTreeMap;

/// How near the pointer must be to a handle to take it, in screen pixels.
const REACH: f64 = 9.0;
/// Objects this near (points) to a line they can be lined up with jump onto it.
const SNAP: f64 = canvas::SNAP_THRESHOLD_PT;
/// A paragraph read differently after a move is still the same one when its box is this near
/// (all four sides together, in points) to where it was put.
const STILL_THERE: f64 = 60.0;
/// The colour of the lines shown while an object is lined up with something.
const GUIDE: (f64, f64, f64) = (0.18, 0.76, 0.49);
/// The colour of the guides pulled out of the rulers.
const OWN_GUIDE: (f64, f64, f64) = (0.0, 0.65, 0.8);

/// A picture copied from the page: its file, where it stood and how often it was pasted.
pub(super) struct PictureClip {
    ending: &'static str,
    bytes: Vec<u8>,
    page: usize,
    /// Its box on its page as shown, in points, y down.
    rect: Rect,
    pastes: u32,
}

/// Something on the page that can be picked.
#[derive(Clone, Debug)]
pub(super) struct Item {
    pub target: ObjectTarget,
    /// Its box on the page as shown, in points, y down.
    pub rect: Rect,
    /// Its box in the page's user space.
    pub user: Rect,
    /// `"text"`, `"image"`, `"form"` (a drawing or a group) or `"shape"`.
    pub content: &'static str,
    pub text: Option<String>,
    /// It stands at an angle that is no quarter turn. Pulling one side of it would skew it.
    pub turned: bool,
    /// The parts a group paints, as shown like `rect`. A click takes the group only on one of
    /// them. Empty for everything but groups.
    pub parts: Vec<Rect>,
}

impl Item {
    pub fn is_text(&self) -> bool {
        self.content == "text"
    }

    /// A paragraph of the page (and not a text label added as one piece).
    pub fn is_paragraph(&self) -> bool {
        self.target.kind == ObjectKind::Text
    }

    pub fn is_picture(&self) -> bool {
        self.content == "image"
    }

    fn passes(&self, filter: ObjectFilter) -> bool {
        match filter {
            ObjectFilter::All => true,
            ObjectFilter::Text => self.is_text(),
            ObjectFilter::Images => self.is_picture(),
            ObjectFilter::Shapes => matches!(self.content, "form" | "shape"),
        }
    }
}

/// What the pointer is doing while its button is down.
enum Action {
    Move,
    Resize(Handle),
    Rotate,
    /// A rectangle is drawn around the objects to select.
    Around,
    /// An edge or corner of the crop frame is pulled.
    Crop(Handle),
}

struct ObjectDrag {
    action: Action,
    start: (f64, f64),
    now: (f64, f64),
    /// The boxes the selected objects would have if the button were let go now.
    boxes: Vec<Rect>,
    /// How far they would be turned, in degrees clockwise.
    angle: f64,
    lines: Vec<GuideLine>,
    /// The objects selected before a rectangle was drawn (it adds to them with Shift held).
    kept: Vec<ObjectTarget>,
}

/// What the window shows about the selection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObjectInfo {
    pub count: usize,
    pub paragraphs: usize,
    pub pictures: usize,
    /// The box around the selection on the page, in points, y down.
    pub rect: Rect,
    /// How far the one selected object is turned, in degrees clockwise.
    pub angle: f64,
    pub cropping: bool,
    /// How solid the one selected picture is, where that is known.
    pub opacity: Option<f64>,
}

/// The state of the object tool.
#[derive(Default)]
pub(super) struct Objects {
    pub on: Cell<bool>,
    pub filter: Cell<ObjectFilter>,
    /// The page the selection is on.
    pub page: Cell<usize>,
    /// What is on that page, the topmost last.
    pub items: RefCell<Vec<Item>>,
    /// The picked ones; the others are lined up to the first one.
    pub chosen: RefCell<Vec<ObjectTarget>>,
    drag: RefCell<Option<ObjectDrag>>,
    clip: RefCell<Option<ObjectClipboard>>,
    /// The part of the selected picture to keep, while it is cropped.
    pub crop: Cell<Option<Rect>>,
    guides: RefCell<BTreeMap<usize, PageGuides>>,
    grid: Cell<GridConfig>,
    /// The installed font for letters a document's font lacks, if one was chosen.
    pub fallback: RefCell<Option<String>>,
}

impl PageView {
    pub fn object_mode(&self) -> bool {
        self.objects.on.get()
    }

    pub fn set_object_mode(&self, on: bool) {
        if self.objects.on.get() == on {
            return;
        }
        self.stop_editing();
        self.clear_picture();
        self.add_text_mode.set(false);
        if on {
            self.cancel_shape_tool();
        }
        self.drop_objects();
        self.objects.on.set(on);
        self.changed();
    }

    /// The keys go to the selection again, after a menu or a dialog had them.
    pub fn focus_objects(&self) {
        if self.object_mode() && self.cursor_layer.parent().is_some() {
            self.cursor_layer.grab_focus();
        }
    }

    pub fn set_object_filter(&self, filter: ObjectFilter) {
        self.objects.filter.set(filter);
        self.clear_picture();
        let items = self.objects.items.borrow();
        self.objects
            .chosen
            .borrow_mut()
            .retain(|t| items.iter().any(|i| i.target == *t && i.passes(filter)));
        drop(items);
        self.show_objects();
    }

    /// Nothing is selected any more.
    pub(super) fn drop_objects(&self) {
        self.objects.drag.take();
        self.objects.crop.set(None);
        self.objects.items.borrow_mut().clear();
        if self.objects.chosen.borrow_mut().drain(..).count() > 0 {
            self.remove_cursor_layer();
        }
    }

    /// The document changed from outside the tool (undo, another document): the selection goes.
    pub(super) fn forget_objects(&self) {
        self.drop_objects();
        self.objects.guides.borrow_mut().clear();
    }

    /// The objects of page `index`, the bottom one first.
    pub(super) fn read_objects(&self, index: usize) -> Vec<Item> {
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return Vec::new();
        };
        let objects = match d.editable_objects(index) {
            Ok(objects) => objects,
            Err(e) => {
                drop(guard);
                self.report(&format!("the objects of this page cannot be read: {e}"));
                return Vec::new();
            }
        };
        let blocks = d.text_blocks(index);
        let images = d.page_images(index);
        // What the groups paint. Their own boxes say nothing: a book's header can be a group
        // with a box as large as the page, and a click anywhere picked it.
        let grouped = objects.iter().any(|o| o.content_type == "form");
        let parts: Option<BTreeMap<usize, Vec<Rect>>> = if grouped {
            d.group_parts(index).ok().map(|p| p.into_iter().collect())
        } else {
            None
        };
        let size = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index).map(|p| (p.width_pt, p.height_pt)));
        let is_turned = |target: ObjectTarget| match target.kind {
            ObjectKind::Text => blocks
                .get(target.index)
                .is_some_and(|b| b.rotation.abs() > 0.01),
            ObjectKind::Image => images.get(target.index).is_some_and(|i| {
                let [a, b, c, d, ..] = i.matrix;
                let small = 1e-3 * (a.abs() + b.abs() + c.abs() + d.abs());
                (a.abs() > small || d.abs() > small) && (b.abs() > small || c.abs() > small)
            }),
            ObjectKind::Added => false,
        };
        let map = super::ViewMap::of(d, index);
        let view_of = |user: Rect| map.map(|m| m.rect(user));
        // The engine lists the added ones first, but they are drawn over the others.
        let (added, own): (Vec<EditableObject>, Vec<_>) = objects
            .into_iter()
            .partition(|o| o.target.kind == ObjectKind::Added);
        let (text, rest): (Vec<_>, Vec<_>) = own
            .into_iter()
            .partition(|o| o.target.kind == ObjectKind::Text);
        rest.into_iter()
            .chain(text)
            .chain(added)
            .filter_map(|o| {
                let mut item = Item {
                    target: o.target,
                    turned: is_turned(o.target),
                    rect: view_of(o.rect)?,
                    user: o.rect,
                    content: o.content_type,
                    text: o.text,
                    parts: Vec::new(),
                };
                if item.content == "form" {
                    let own = match parts.as_ref() {
                        Some(parts) => parts.get(&item.target.index).cloned().unwrap_or_default(),
                        // The page could not be read whole: the group's own box has to do.
                        None => vec![item.user],
                    };
                    item.user = pictures::group_frame(&own, size?)?;
                    item.rect = view_of(item.user)?;
                    item.parts = own.into_iter().filter_map(view_of).collect();
                }
                Some(item)
            })
            .collect()
    }

    /// Reads page `index` again if the tool was on another one; a selection there goes.
    fn objects_on(&self, index: usize) {
        if self.objects.page.get() != index || self.objects.items.borrow().is_empty() {
            self.drop_objects();
            self.objects.page.set(index);
            *self.objects.items.borrow_mut() = self.read_objects(index);
        }
    }

    /// The selected objects, the anchor first.
    pub(super) fn chosen_items(&self) -> Vec<Item> {
        let items = self.objects.items.borrow();
        self.objects
            .chosen
            .borrow()
            .iter()
            .filter_map(|t| items.iter().find(|i| i.target == *t).cloned())
            .collect()
    }

    pub fn object_info(&self) -> ObjectInfo {
        let items = self.chosen_items();
        let Some(first) = items.first() else {
            return ObjectInfo::default();
        };
        let rect = items.iter().fold(first.rect, |b, i| union(b, i.rect));
        let angle = match items.as_slice() {
            [one] => self.object_angle(one),
            _ => 0.0,
        };
        ObjectInfo {
            count: items.len(),
            paragraphs: items.iter().filter(|i| i.is_paragraph()).count(),
            pictures: items.iter().filter(|i| i.is_picture()).count(),
            rect,
            angle,
            cropping: self.objects.crop.get().is_some(),
            opacity: match items.as_slice() {
                [one] if one.target.kind == ObjectKind::Added => self
                    .with_session(|d| {
                        let page = self.objects.page.get();
                        match &d
                            .added()
                            .iter()
                            .filter(|a| a.page == page)
                            .nth(one.target.index)?
                            .content
                        {
                            AddedContent::Image(i) => i.opacity,
                            _ => None,
                        }
                    })
                    .flatten(),
                [one] if one.is_picture() => {
                    let page = self.objects.page.get();
                    self.image_index(page, one).and_then(|i| {
                        self.with_session(|d| d.page_images(page).get(i).map(|p| p.opacity))
                            .flatten()
                    })
                }
                _ => None,
            },
        }
    }

    /// How far an object is turned on its page, in degrees clockwise.
    fn object_angle(&self, item: &Item) -> f64 {
        let page = self.objects.page.get();
        let up = if item.is_paragraph() {
            self.with_session(|d| {
                d.text_blocks(page)
                    .get(item.target.index)
                    .map(|b| b.rotation)
            })
            .flatten()
        } else if let Some(shape) = self.added_shape(page, item) {
            Some(shape.rotation)
        } else {
            self.image_index(page, item).and_then(|i| {
                let [a, b, c, d, ..] =
                    self.with_session(|s| s.page_images(page).get(i).map(|image| image.matrix))??;
                // A mirrored picture is read from its upright side.
                let mirrored = a * d - b * c < 0.0;
                Some(if mirrored { (-c).atan2(d) } else { b.atan2(a) }.to_degrees())
            })
        };
        up.map_or(0.0, |up| canvas::normalize_angle(-up))
    }

    /// Turns the one selected object so that it stands at `degrees` clockwise.
    pub fn set_object_angle(&self, degrees: f64) {
        let by = canvas::normalize_angle(degrees - self.object_info().angle);
        if by.abs() > 0.01 {
            self.turn_object(by);
        }
    }

    /// The frames are drawn again, on a layer over the selection's page that takes the keys.
    pub(super) fn show_objects(&self) {
        let page = self.objects.page.get();
        let Some(overlay) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(page).map(|p| p.overlay.clone()))
        else {
            return;
        };
        let parent = self.cursor_layer.parent().and_downcast::<gtk::Overlay>();
        if parent.as_ref() != Some(&overlay) {
            self.remove_cursor_layer();
            overlay.add_overlay(&self.cursor_layer);
        }
        self.redraw_cursor_layer();
        self.cursor_layer.grab_focus();
        self.changed();
    }

    /// The topmost object at a point. One of the page's own that covers nearly the whole page (a
    /// background, or a scan) is taken only when nothing else is there. One added in Redsnout Editor is
    /// drawn over everything of the page's own, so it is taken however big it is: a big picture
    /// stretched over a paragraph let a click on it pick the paragraph hidden under it, and
    /// Delete then took that paragraph away unseen.
    fn object_at(&self, px: f64, py: f64) -> Option<ObjectTarget> {
        let size = self.object_page_size()?;
        let filter = self.objects.filter.get();
        let items = self.objects.items.borrow();
        let here: Vec<&Item> = items
            .iter()
            .filter(|i| i.passes(filter))
            .filter(|i| {
                let near = |r: &Rect| {
                    let [x0, y0, x1, y1] = *r;
                    pictures::contains([x0 - 2.0, y0 - 2.0, x1 + 2.0, y1 + 2.0], (px, py))
                };
                near(&i.rect) && (i.parts.is_empty() || i.parts.iter().any(near))
            })
            .collect();
        here.iter()
            .rev()
            .find(|i| i.target.kind == ObjectKind::Added || !pictures::is_background(i.rect, size))
            .or_else(|| here.last())
            .map(|i| i.target)
    }

    fn object_page_size(&self) -> Option<(f64, f64)> {
        self.doc
            .borrow()
            .as_ref()?
            .pages
            .get(self.objects.page.get())
            .map(|p| (p.width_pt, p.height_pt))
    }

    /// The handle of the one selected object at a point.
    fn handle_for(&self, items: &[Item], px: f64, py: f64) -> Option<Handle> {
        let per_point = self.per_point(self.objects.page.get())?;
        let [one] = items else { return None };
        let found = canvas::handle_at(one.rect, (px, py), per_point, REACH, can_turn(one))?;
        if handles_of(one).contains(&found) {
            return Some(found);
        }
        // At the end of a flat shape a corner answers first: the end's own handle is meant.
        let reach = REACH / per_point;
        handles_of(one)
            .iter()
            .copied()
            .filter(|h| flat(one) && *h != Handle::Rotate)
            .find(|h| {
                let (x, y) = canvas::handle_point(one.rect, *h, per_point);
                (px - x).abs() <= reach && (py - y).abs() <= reach
            })
    }

    /// A press on page `index` while the object tool is on.
    pub(super) fn press_object(&self, index: usize, px: f64, py: f64, presses: i32, add: bool) {
        // While cropping, the press is for the crop frame.
        if let Some(crop) = self.objects.crop.get()
            && self.objects.page.get() == index
        {
            let per_point = self.per_point(index).unwrap_or(1.0);
            if let Some(handle) = canvas::handle_at(crop, (px, py), per_point, REACH, false) {
                self.begin_object_drag(Action::Crop(handle), (px, py), vec![crop]);
            }
            return;
        }
        self.clear_picture();
        self.objects_on(index);
        let items = self.chosen_items();
        if let Some(handle) = self.handle_for(&items, px, py).filter(|_| !add) {
            let action = match handle {
                Handle::Rotate => Action::Rotate,
                other => Action::Resize(other),
            };
            self.begin_object_drag(action, (px, py), items.iter().map(|i| i.rect).collect());
            return;
        }
        let hit = self.object_at(px, py);
        // A double click on a paragraph goes on to typing in it.
        if presses == 2
            && let Some(t) = hit
            && t.kind == ObjectKind::Text
        {
            let per_point = self.per_point(index).unwrap_or(1.0);
            self.set_object_mode(false);
            self.click(index, px * per_point, py * per_point, 1, false);
            return;
        }
        if !add && self.select_drawing_at(index, px, py, hit) {
            return;
        }
        match hit {
            Some(t) => {
                {
                    let mut chosen = self.objects.chosen.borrow_mut();
                    let at = chosen.iter().position(|c| *c == t);
                    match (add, at) {
                        (true, Some(i)) => {
                            chosen.remove(i);
                        }
                        (true, None) => chosen.push(t),
                        (false, None) => *chosen = vec![t],
                        (false, Some(_)) => {}
                    }
                }
                self.show_objects();
                let boxes: Vec<Rect> = self.chosen_items().iter().map(|i| i.rect).collect();
                if !boxes.is_empty() && !add {
                    self.begin_object_drag(Action::Move, (px, py), boxes);
                }
            }
            None => {
                if !add {
                    self.objects.chosen.borrow_mut().clear();
                }
                self.show_objects();
                self.begin_object_drag(Action::Around, (px, py), Vec::new());
            }
        }
    }

    /// Selects the shape the page itself draws at a point (a line, a bar, a tick box), when that is
    /// what is meant there: `hit`, the object there, is a picture or a group larger than it, or
    /// there is none. Such a shape can only be deleted. Gives whether one is selected now.
    fn select_drawing_at(&self, index: usize, px: f64, py: f64, hit: Option<ObjectTarget>) -> bool {
        if !matches!(
            self.objects.filter.get(),
            ObjectFilter::All | ObjectFilter::Shapes
        ) {
            return false;
        }
        let over = match hit {
            None => None,
            Some(t) if t.kind == ObjectKind::Image => self
                .objects
                .items
                .borrow()
                .iter()
                .find(|i| i.target == t)
                .map(|i| i.rect),
            Some(_) => return false,
        };
        let area = |r: Rect| (r[2] - r[0]) * (r[3] - r[1]);
        let Some(drawing) = self
            .drawing_at(index, px, py)
            .filter(|d| over.is_none_or(|o| area(d.rect) < area(o)))
        else {
            return false;
        };
        self.objects.chosen.borrow_mut().clear();
        self.drawing.replace(Some(drawing));
        self.show_objects();
        true
    }

    /// A right click at a point: what is there is selected, unless it already is.
    pub(super) fn select_under(&self, index: usize, px: f64, py: f64) {
        if self.objects.crop.get().is_some() {
            return;
        }
        self.clear_picture();
        self.objects_on(index);
        let hit = self.object_at(px, py);
        if self.select_drawing_at(index, px, py, hit) {
            return;
        }
        match hit {
            Some(t) if self.objects.chosen.borrow().contains(&t) => {}
            Some(t) => *self.objects.chosen.borrow_mut() = vec![t],
            None => self.objects.chosen.borrow_mut().clear(),
        }
        self.show_objects();
    }

    fn begin_object_drag(&self, action: Action, at: (f64, f64), boxes: Vec<Rect>) {
        let kept = self.objects.chosen.borrow().clone();
        self.objects.drag.replace(Some(ObjectDrag {
            action,
            start: at,
            now: at,
            boxes,
            angle: 0.0,
            lines: Vec::new(),
            kept,
        }));
    }

    /// The pointer moved with the button down; `shift` keeps the shape, or turns in steps.
    /// Gives whether the object tool took it.
    pub(super) fn drag_object(&self, px: f64, py: f64, shift: bool) -> bool {
        if !self.objects.on.get() {
            return false;
        }
        let Some(mut drag) = self.objects.drag.take() else {
            return true;
        };
        let Some(size) = self.object_page_size() else {
            return true;
        };
        let items = self.chosen_items();
        let others: Vec<Rect> = {
            let chosen = self.objects.chosen.borrow();
            self.objects
                .items
                .borrow()
                .iter()
                .filter(|i| !chosen.contains(&i.target))
                .filter(|i| !pictures::is_background(i.rect, size))
                .map(|i| i.rect)
                .collect()
        };
        let page = self.objects.page.get();
        let guides = self
            .objects
            .guides
            .borrow()
            .get(&page)
            .cloned()
            .unwrap_or_default();
        let grid = self.objects.grid.get();
        // The page's own margin, if it says one; else an inch.
        let margin = self
            .with_session(|d| d.page_margins(page))
            .flatten()
            .map_or(72.0, |m| m[3]);
        let near = canvas::Surroundings {
            others: &others,
            page_size: size,
            margin_pt: margin,
            guides: &guides,
            grid: Some(&grid),
            threshold_pt: SNAP,
        };
        drag.now = (px, py);
        drag.lines.clear();
        match drag.action {
            Action::Move => {
                let Some(first) = items.first() else {
                    return true;
                };
                let whole = items.iter().fold(first.rect, |b, i| union(b, i.rect));
                let (mut dx, mut dy) = (px - drag.start.0, py - drag.start.1);
                // Shift keeps to a straight line, across or down.
                if shift {
                    if dx.abs() >= dy.abs() {
                        dy = 0.0;
                    } else {
                        dx = 0.0;
                    }
                }
                let wanted = pictures::translate(whole, dx, dy);
                let (snapped, lines) = canvas::snap_move(wanted, &near);
                let (mut sx, mut sy) = (snapped[0] - whole[0], snapped[1] - whole[1]);
                if shift {
                    if dy == 0.0 {
                        sy = 0.0;
                    } else if dx == 0.0 {
                        sx = 0.0;
                    }
                }
                drag.lines = lines;
                drag.boxes = items
                    .iter()
                    .map(|i| pictures::translate(i.rect, sx, sy))
                    .collect();
            }
            Action::Resize(handle) => {
                let Some(first) = items.first() else {
                    return true;
                };
                // A picture keeps its shape when pulled at a corner, as in Word; its sides
                // stretch it.
                let corner = matches!(
                    handle,
                    Handle::TopLeft | Handle::TopRight | Handle::BottomLeft | Handle::BottomRight
                );
                let shift = shift || first.turned || (corner && first.is_picture());
                let wanted = canvas::resize_rect(
                    first.rect,
                    handle,
                    (px, py),
                    shift,
                    pictures::least_side(first.rect),
                );
                // With Shift the shape is kept, which lining up one edge would undo.
                if shift {
                    drag.boxes = vec![wanted];
                } else {
                    let (snapped, lines) = canvas::snap_resize(wanted, handle, &near);
                    drag.boxes = vec![snapped];
                    drag.lines = lines;
                }
            }
            Action::Rotate => {
                if let Some(first) = items.first() {
                    drag.angle = canvas::rotation_angle_deg(first.rect, (px, py), shift);
                }
            }
            Action::Around => {
                let around = pictures::normalized([drag.start.0, drag.start.1, px, py]);
                let filter = self.objects.filter.get();
                let mut chosen = drag.kept.clone();
                for i in self.objects.items.borrow().iter() {
                    let touched = i.rect[0] < around[2]
                        && i.rect[2] > around[0]
                        && i.rect[1] < around[3]
                        && i.rect[3] > around[1];
                    if touched
                        && i.passes(filter)
                        && !pictures::is_background(i.rect, size)
                        && !chosen.contains(&i.target)
                    {
                        chosen.push(i.target);
                    }
                }
                *self.objects.chosen.borrow_mut() = chosen;
            }
            Action::Crop(handle) => {
                if let (Some(from), Some(whole)) = (drag.boxes.first(), items.first()) {
                    let r = canvas::resize_rect(*from, handle, (px, py), shift, pictures::MIN_SIZE);
                    let w = whole.rect;
                    let kept = [
                        r[0].max(w[0]),
                        r[1].max(w[1]),
                        r[2].min(w[2]),
                        r[3].min(w[3]),
                    ];
                    self.objects.crop.set(Some(kept));
                }
            }
        }
        self.objects.drag.replace(Some(drag));
        self.cursor_layer.queue_draw();
        true
    }

    /// The button was let go: what the drag showed is done.
    pub(super) fn finish_object_drag(&self) -> bool {
        if !self.objects.on.get() {
            return false;
        }
        let Some(drag) = self.objects.drag.take() else {
            return true;
        };
        let moved = (drag.now.0 - drag.start.0).hypot(drag.now.1 - drag.start.1) > 0.5;
        let items = self.chosen_items();
        match (drag.action, items.first()) {
            (Action::Around, _) => self.changed(),
            (Action::Move, Some(first)) if moved => {
                let by = [
                    drag.boxes[0][0] - first.rect[0],
                    drag.boxes[0][1] - first.rect[1],
                ];
                self.move_objects(by);
            }
            (Action::Resize(_), Some(first)) if moved && drag.boxes[0] != first.rect => {
                self.resize_objects(&[(first.clone(), drag.boxes[0])]);
            }
            (Action::Rotate, Some(_)) if drag.angle.abs() > 0.05 => {
                self.turn_object(drag.angle);
            }
            _ => {}
        }
        self.cursor_layer.queue_draw();
        true
    }

    /// Does `edit` on the selection's page; afterwards the same objects are selected, found
    /// again by what they are and near the boxes in `expected`.
    pub(super) fn apply_object_edit(&self, edit: Edit, expected: Vec<(Item, Rect)>) -> bool {
        let page = self.objects.page.get();
        if !self.apply_pictures_edit(&[page], edit) {
            self.cursor_layer.queue_draw();
            return false;
        }
        self.find_again(page, expected);
        true
    }

    /// Selects on page `page`, as it is now, the objects that were `expected`.
    pub(super) fn find_again(&self, page: usize, expected: Vec<(Item, Rect)>) {
        let items = self.read_objects(page);
        let mut chosen: Vec<ObjectTarget> = Vec::new();
        for (old, rect) in expected {
            let nearest = |same: bool| {
                items
                    .iter()
                    .filter(|i| !chosen.contains(&i.target))
                    .filter(|i| i.is_text() == old.is_text() && i.is_picture() == old.is_picture())
                    .filter(|i| {
                        !same || !i.is_text() || same_words(i.text.as_deref(), old.text.as_deref())
                    })
                    .min_by(|a, b| off_by(a.rect, rect).total_cmp(&off_by(b.rect, rect)))
            };
            // At its new place a paragraph may be read a little differently (with a row of its
            // neighbour, or less one of its own): then it is the one that stands there.
            let best = nearest(true).or_else(|| {
                let there = nearest(false)?;
                (off_by(there.rect, rect) < STILL_THERE).then_some(there)
            });
            if let Some(i) = best {
                chosen.push(i.target);
            }
        }
        self.objects.page.set(page);
        *self.objects.items.borrow_mut() = items;
        *self.objects.chosen.borrow_mut() = chosen;
        self.show_objects();
    }

    fn moved_by(items: &[Item], by: [f64; 2]) -> Vec<(Item, Rect)> {
        items
            .iter()
            .map(|i| (i.clone(), pictures::translate(i.rect, by[0], by[1])))
            .collect()
    }

    /// Moves the whole selection by this much, in points on the page as shown.
    pub fn move_objects(&self, by: [f64; 2]) {
        let items = self.chosen_items();
        if items.is_empty() || (by[0].abs() < 0.01 && by[1].abs() < 0.01) {
            return;
        }
        let page = self.objects.page.get();
        let Some(offset) = self.user_offset(page, by) else {
            return;
        };
        let edit = Edit::MoveObjects {
            page,
            objects: items.iter().map(|i| i.target).collect(),
            offset,
        };
        self.apply_object_edit(edit, Self::moved_by(&items, by));
    }

    fn user_offset(&self, page: usize, by: [f64; 2]) -> Option<[f64; 2]> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        doc.session.get(doc.id)?.object_move_offset(page, by).ok()
    }

    /// Moves each object of the selection by its own amount, as one step.
    fn move_each(&self, label: &str, by: &[[f64; 2]]) {
        let items = self.chosen_items();
        let page = self.objects.page.get();
        let mut edits = Vec::new();
        let mut expected = Vec::new();
        for (item, d) in items.iter().zip(by) {
            expected.push((item.clone(), pictures::translate(item.rect, d[0], d[1])));
            if (d[0].abs() > 0.01 || d[1].abs() > 0.01)
                && let Some(offset) = self.user_offset(page, *d)
            {
                edits.push(Edit::MoveObjects {
                    page,
                    objects: vec![item.target],
                    offset,
                });
            }
        }
        if !edits.is_empty() {
            let edit = Edit::Batch {
                label: label.into(),
                edits,
            };
            self.apply_object_edit(edit, expected);
        }
    }

    pub fn align_objects(&self, kind: AlignKind) {
        if let Some(size) = self.object_page_size() {
            let rects: Vec<Rect> = self.chosen_items().iter().map(|i| i.rect).collect();
            self.move_each("Align", &canvas::compute_align(&rects, 0, size, kind));
        }
    }

    pub fn center_objects(&self, kind: CenterPageKind) {
        if let Some(size) = self.object_page_size() {
            let rects: Vec<Rect> = self.chosen_items().iter().map(|i| i.rect).collect();
            self.move_each(
                "Center on page",
                &canvas::compute_center_on_page(&rects, size, kind),
            );
        }
    }

    pub fn distribute_objects(&self, kind: DistributeKind) {
        let rects: Vec<Rect> = self.chosen_items().iter().map(|i| i.rect).collect();
        self.move_each("Distribute", &canvas::compute_distribute(&rects, kind));
    }

    pub fn match_objects(&self, kind: MatchSizeKind) {
        let items = self.chosen_items();
        let rects: Vec<Rect> = items.iter().map(|i| i.rect).collect();
        let wanted = canvas::compute_match_size(&rects, 0, kind);
        let changes: Vec<(Item, Rect)> = items.into_iter().zip(wanted).skip(1).collect();
        self.resize_objects(&changes);
    }

    /// Gives each of these objects the box beside it, as one step.
    fn resize_objects(&self, changes: &[(Item, Rect)]) {
        let page = self.objects.page.get();
        let edits: Vec<Edit> = changes
            .iter()
            .filter(|(i, r)| off_by(i.rect, *r) > 0.05)
            .filter_map(|(i, r)| self.resize_edit(page, i, *r))
            .collect();
        let edit = match edits.len() {
            0 => return,
            1 => edits.into_iter().next(),
            _ => Some(Edit::Batch {
                label: "Resize".into(),
                edits,
            }),
        };
        // Whatever of the selection is not resized stays selected, the anchor first.
        let expected = self
            .chosen_items()
            .into_iter()
            .map(|i| {
                let rect = changes
                    .iter()
                    .find(|(c, _)| c.target == i.target)
                    .map_or(i.rect, |(_, r)| *r);
                (i, rect)
            })
            .collect();
        if let Some(edit) = edit {
            self.apply_object_edit(edit, expected);
        }
    }

    fn resize_edit(&self, page: usize, item: &Item, rect: Rect) -> Option<Edit> {
        match item.target.kind {
            // The letters keep their size: the paragraph takes its rows to the new width.
            ObjectKind::Text => {
                let moved = rect[0] - item.rect[0];
                let offset = (moved.abs() > 0.01)
                    .then(|| self.user_offset(page, [moved, 0.0]))
                    .flatten();
                let style = BlockStyle {
                    width: Some(rect[2] - rect[0]),
                    offset,
                    paragraphs: true,
                    ..BlockStyle::default()
                };
                self.block_edit(page, item.target.index, style)
            }
            ObjectKind::Image => {
                let user = self.user_rect(page, rect)?;
                let change = ImageEdit::Transform(pictures::rect_to_rect(item.user, user));
                Some(Edit::EditPageImage {
                    page,
                    index: item.target.index,
                    change,
                })
            }
            ObjectKind::Added => {
                let height = self.object_page_size()?.1;
                let guard = self.doc.borrow();
                let doc = guard.as_ref()?;
                let d = doc.session.get(doc.id)?;
                let added = d
                    .added()
                    .iter()
                    .filter(|a| a.page == page)
                    .nth(item.target.index)?;
                Some(Edit::UpdateContent {
                    page,
                    index: item.target.index,
                    content: added.content.with_rect(view_to_display(rect, height)),
                })
            }
        }
    }

    /// The edit that gives paragraph `block` this style and leaves its words as they are.
    fn block_edit(&self, page: usize, block: usize, style: BlockStyle) -> Option<Edit> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let b = doc
            .session
            .get(doc.id)?
            .text_blocks(page)
            .into_iter()
            .nth(block)?;
        Some(Edit::EditTextBlock {
            page,
            block,
            text: b.reflow_text,
            style,
        })
    }

    pub(super) fn user_rect(&self, page: usize, view: Rect) -> Option<Rect> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let d = doc.session.get(doc.id)?;
        let a = d.measurement_to_user(page, [view[0], view[1]]).ok()?;
        let b = d.measurement_to_user(page, [view[2], view[3]]).ok()?;
        Some(pictures::normalized([a[0], a[1], b[0], b[1]]))
    }

    /// The number of a picture or drawing among everything of the kind the page draws, which is
    /// what picture edits go by. An added picture is found by its box.
    pub(super) fn image_index(&self, page: usize, item: &Item) -> Option<usize> {
        self.target_image_index(page, item.target, item.user)
    }

    /// [`Self::image_index`] for an object given by its target and its box in user space.
    pub(super) fn target_image_index(
        &self,
        page: usize,
        target: ObjectTarget,
        user: Rect,
    ) -> Option<usize> {
        match target.kind {
            ObjectKind::Text => None,
            ObjectKind::Image => Some(target.index),
            ObjectKind::Added => {
                let guard = self.doc.borrow();
                let doc = guard.as_ref()?;
                let d = doc.session.get(doc.id)?;
                let added = d
                    .added()
                    .iter()
                    .filter(|a| a.page == page)
                    .nth(target.index)?;
                let AddedContent::Image(ai) = &added.content else {
                    return None;
                };
                d.page_images(page)
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.object == Some(ai.image))
                    .min_by(|(_, a), (_, b)| off_by(a.rect, user).total_cmp(&off_by(b.rect, user)))
                    .map(|(i, _)| i)
            }
        }
    }

    /// Turns the one selected object by `degrees` clockwise about its middle.
    pub fn turn_object(&self, degrees: f64) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        let page = self.objects.page.get();
        let quarter = (degrees / 90.0).round() * 90.0;
        let edit = if item.is_paragraph() {
            let now = -self.object_info().angle;
            let style = BlockStyle {
                rotation: Some(canvas::normalize_angle(now - degrees)),
                paragraphs: true,
                ..BlockStyle::default()
            };
            self.block_edit(page, item.target.index, style)
        } else if let Some(shape) = self.added_shape(page, item) {
            let mut shape = shape;
            shape.rotation -= degrees;
            Some(Edit::UpdateShape {
                page,
                index: item.target.index,
                shape,
            })
        } else {
            self.image_index(page, item)
                .map(|index| Edit::EditPageImage {
                    page,
                    index,
                    change: if (degrees - quarter).abs() < 0.01 {
                        ImageEdit::Rotate((quarter / 90.0) as i32)
                    } else {
                        ImageEdit::RotateBy(degrees)
                    },
                })
        };
        match edit {
            Some(edit) => {
                self.apply_object_edit(edit, vec![(item.clone(), item.rect)]);
            }
            None => self.report("This object cannot be turned."),
        }
    }

    pub(super) fn added_shape(
        &self,
        page: usize,
        item: &Item,
    ) -> Option<pdfcraft_engine::PageShape> {
        if item.target.kind != ObjectKind::Added {
            return None;
        }
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let d = doc.session.get(doc.id)?;
        match &d
            .added()
            .iter()
            .filter(|a| a.page == page)
            .nth(item.target.index)?
            .content
        {
            AddedContent::Shape(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// Mirrors the selected picture or drawing, left to right or top to bottom.
    pub fn flip_object(&self, horizontal: bool) {
        self.change_image(ImageEdit::Flip { horizontal });
    }

    /// Slants the selected picture or drawing by these angles, in degrees.
    pub fn shear_object(&self, across: f64, down: f64) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        let m = canvas::shear_affine_matrix(item.user, across, down);
        self.change_image(ImageEdit::Transform(m));
    }

    /// Does one picture edit on the one selected picture or drawing.
    pub(super) fn change_image(&self, change: ImageEdit) -> bool {
        let items = self.chosen_items();
        let [item] = items.as_slice() else {
            return false;
        };
        let page = self.objects.page.get();
        let Some(index) = self.image_index(page, item) else {
            self.report("This works on pictures and drawings only.");
            return false;
        };
        let edit = Edit::EditPageImage {
            page,
            index,
            change,
        };
        self.apply_object_edit(edit, vec![(item.clone(), item.rect)])
    }

    /// Puts the selected object in front of or behind others.
    pub fn arrange_object(&self, order: ArrangeOrder) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else {
            self.report("Select one object to move it in front or behind.");
            return;
        };
        let edit = Edit::ArrangeObject {
            page: self.objects.page.get(),
            target: item.target,
            order,
        };
        self.apply_object_edit(edit, vec![(item.clone(), item.rect)]);
    }

    /// Puts the selection's box at exact numbers: left, top, width and height in points.
    pub fn place_object(&self, rect: Rect) {
        let items = self.chosen_items();
        let info = self.object_info();
        let same_size = (rect[2] - rect[0] - (info.rect[2] - info.rect[0])).abs() < 0.02
            && (rect[3] - rect[1] - (info.rect[3] - info.rect[1])).abs() < 0.02;
        if same_size {
            self.move_objects([rect[0] - info.rect[0], rect[1] - info.rect[1]]);
        } else if let [one] = items.as_slice() {
            self.resize_objects(&[(one.clone(), rect)]);
        }
    }

    pub fn select_all_objects(&self) {
        let page = if self.objects.chosen.borrow().is_empty() {
            self.current_page()
        } else {
            self.objects.page.get()
        };
        self.clear_picture();
        self.objects_on(page);
        let Some(size) = self.object_page_size() else {
            return;
        };
        let filter = self.objects.filter.get();
        let all = self
            .objects
            .items
            .borrow()
            .iter()
            .filter(|i| i.passes(filter) && !pictures::is_background(i.rect, size))
            .map(|i| i.target)
            .collect();
        *self.objects.chosen.borrow_mut() = all;
        self.show_objects();
    }

    pub fn delete_objects(&self) {
        let drawing = self.drawing.borrow().as_ref().map(|d| (d.page, d.index));
        if let Some((page, index)) = drawing {
            self.clear_picture();
            self.objects.page.set(page);
            self.apply_object_edit(Edit::DeleteDrawing { page, index }, Vec::new());
            return;
        }
        let targets = self.objects.chosen.borrow().clone();
        let page = self.objects.page.get();
        if let Some(edit) = Edit::delete_objects(page, targets) {
            self.apply_object_edit(edit, Vec::new());
        }
    }

    /// Copies the selected objects, to paste on any page, also of another document.
    pub fn copy_objects(&self, cut: bool) -> bool {
        let targets = self.objects.chosen.borrow().clone();
        if targets.is_empty() {
            return false;
        }
        let copied = self.with_session(|d| d.copy_objects(self.objects.page.get(), &targets));
        match copied {
            Some(Ok(clip)) => {
                self.objects.clip.replace(Some(ObjectClipboard::new(clip)));
                self.changed();
                if cut {
                    self.delete_objects();
                }
                true
            }
            Some(Err(e)) => {
                self.report(&e.to_string());
                false
            }
            None => false,
        }
    }

    /// The selected picture (the one a click picked, with no object tool on) as an object of its
    /// page, and its box in user space.
    fn picked_picture(&self) -> Option<(usize, ObjectTarget, Rect)> {
        let picture = self.picture.borrow();
        let s = picture.as_ref()?;
        let kind_index = match s.which {
            Which::Added(i) => (ObjectKind::Added, i),
            Which::Existing(i) => (ObjectKind::Image, i),
        };
        let target = ObjectTarget {
            kind: kind_index.0,
            index: kind_index.1,
        };
        Some((s.page, target, s.user))
    }

    /// Copies the picked picture (Ctrl+C), to paste on any page and into other programs; with
    /// `cut`, takes it off its page too. Gives whether there was a picture.
    pub(super) fn copy_picked_picture(&self, cut: bool) -> bool {
        let Some((page, target, user)) = self.picked_picture() else {
            return false;
        };
        let Some(index) = self.target_image_index(page, target, user) else {
            return false;
        };
        let Some(rect) = self.picture.borrow().as_ref().map(|s| s.rect) else {
            return false;
        };
        match self.with_session(|d| d.page_image_copy_file(page, index)) {
            Some(Ok((ending, bytes))) => {
                self.put_picture_on_clipboard(page, index);
                self.picture_clip.replace(Some(PictureClip {
                    ending,
                    bytes,
                    page,
                    rect,
                    pastes: 0,
                }));
                if cut {
                    self.remove_picture();
                } else {
                    self.notify("Picture copied");
                }
            }
            Some(Err(e)) => self.report(&format!("This picture cannot be copied: {e}")),
            None => {}
        }
        true
    }

    /// Whether the clipboard holds the picture copied from this program last.
    pub(super) fn own_picture_on_clipboard(&self) -> bool {
        self.picture_clip.borrow().is_some() && self.cursor_layer.clipboard().is_local()
    }

    /// Pastes the copied picture (Ctrl+V) as a new picture, one step down and to the right of
    /// where it was when it goes on the same page, and picks it.
    pub(super) fn paste_picked_picture(&self) {
        let page = match self.picture.borrow().as_ref() {
            Some(s) => s.page,
            None => self.current_page(),
        };
        let (ending, bytes, rect) = {
            let mut guard = self.picture_clip.borrow_mut();
            let Some(clip) = guard.as_mut() else { return };
            // Each paste on the page it came from steps further.
            let steps = if clip.page == page {
                clip.pastes += 1;
                f64::from(clip.pastes)
            } else {
                0.0
            };
            let step = 12.0 * steps;
            let r = clip.rect;
            (
                clip.ending,
                clip.bytes.clone(),
                [r[0] + step, r[1] + step, r[2] + step, r[3] + step],
            )
        };
        self.add_picture_at(&format!("picture.{ending}"), bytes, Some((page, rect)));
    }

    pub fn can_paste_objects(&self) -> bool {
        self.objects.clip.borrow().is_some()
    }

    /// Pastes the copied objects on the selection's page, or on the page in view.
    pub fn paste_objects(&self) {
        let page = if self.objects.chosen.borrow().is_empty() {
            self.current_page()
        } else {
            self.objects.page.get()
        };
        let before: Vec<Item> = self.read_objects(page);
        let edit = {
            let mut clip = self.objects.clip.borrow_mut();
            let Some(clip) = clip.as_mut() else { return };
            self.with_session(|d| clip.paste(d, page))
        };
        match edit {
            Some(Ok(edit)) => {
                self.objects.page.set(page);
                if self.apply_pictures_edit(&[page], edit) {
                    self.select_new(page, &before);
                }
            }
            Some(Err(e)) => self.report(&e),
            None => {}
        }
    }

    /// Selects what is on page `page` now and was not among `before`.
    pub(super) fn select_new(&self, page: usize, before: &[Item]) {
        let items = self.read_objects(page);
        let mut old: Vec<&Item> = before.iter().collect();
        let chosen = items
            .iter()
            .filter(|i| {
                let known = old.iter().position(|o| {
                    o.content == i.content && off_by(o.rect, i.rect) < 0.5 && o.text == i.text
                });
                known.map(|k| old.remove(k)).is_none()
            })
            .map(|i| i.target)
            .collect();
        self.objects.page.set(page);
        *self.objects.items.borrow_mut() = items;
        *self.objects.chosen.borrow_mut() = chosen;
        self.show_objects();
    }

    /// A copy of the selection beside it. What was copied before stays on the clipboard.
    pub fn duplicate_objects(&self) {
        let kept = self.objects.clip.borrow().clone();
        if self.copy_objects(false) {
            self.paste_objects();
            self.objects.clip.replace(kept);
            self.changed();
        }
    }

    /// Puts a copy of the selected objects in the same place on each of `pages`, as one step.
    pub fn place_on_pages(&self, pages: &[usize]) {
        let from = self.objects.page.get();
        let targets = self.objects.chosen.borrow().clone();
        let copied = self.with_session(|d| d.copy_objects(from, &targets));
        let clip = match copied {
            Some(Ok(clip)) => Arc::new(clip),
            Some(Err(e)) => return self.report(&e.to_string()),
            None => return,
        };
        let pages: Vec<usize> = pages.iter().copied().filter(|p| *p != from).collect();
        if pages.is_empty() {
            self.report("Choose at least one other page.");
            return;
        }
        let edits = pages
            .iter()
            .map(|&page| Edit::PasteObjects {
                page,
                clip: clip.clone(),
                offset: [0.0, 0.0],
            })
            .collect();
        let edit = Edit::Batch {
            label: "Place on pages".into(),
            edits,
        };
        if self.apply_pictures_edit(&pages, edit) {
            self.notify(&format!(
                "Placed on {} {}",
                pages.len(),
                if pages.len() == 1 { "page" } else { "pages" }
            ));
        }
    }

    pub(super) fn with_session<T>(
        &self,
        f: impl FnOnce(&pdfcraft_engine::Document) -> T,
    ) -> Option<T> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        doc.session.get(doc.id).map(f)
    }

    /// Makes the selected paragraphs one paragraph.
    pub fn join_text_boxes(&self) {
        let items = self.chosen_items();
        let blocks: Vec<usize> = items
            .iter()
            .filter(|i| i.is_paragraph())
            .map(|i| i.target.index)
            .collect();
        if blocks.len() < 2 {
            self.report("Select two or more text boxes to join them.");
            return;
        }
        let page = self.objects.page.get();
        let before: Vec<Item> = self
            .objects
            .items
            .borrow()
            .iter()
            .filter(|i| !blocks.contains(&i.target.index) || !i.is_paragraph())
            .cloned()
            .collect();
        if self.apply_pictures_edit(&[page], Edit::JoinTextBlocks { page, blocks }) {
            self.select_new(page, &before);
        }
    }

    /// The words of the one selected paragraph.
    pub fn object_text(&self) -> Option<String> {
        let items = self.chosen_items();
        let [item] = items.as_slice() else {
            return None;
        };
        item.is_paragraph().then_some(())?;
        self.with_session(|d| {
            d.text_blocks(self.objects.page.get())
                .get(item.target.index)
                .map(|b| b.reflow_text.clone())
        })?
    }

    /// Cuts the selected paragraph in two after `at` letters.
    pub fn split_text_box(&self, at: usize) {
        self.change_paragraph(|page, block| Edit::SplitTextBlock {
            page,
            block,
            at_char: at,
        });
    }

    /// Takes out the uneven gaps some files put between letters.
    pub fn remove_kerning(&self) {
        self.change_paragraph(|page, block| Edit::RemoveKerning { page, block });
    }

    /// Turns the paragraph's letters into drawn shapes. They can no longer be typed into.
    pub fn text_to_outlines(&self) {
        self.change_paragraph(|page, block| Edit::ConvertTextToOutlines { page, block });
    }

    fn change_paragraph(&self, edit: impl FnOnce(usize, usize) -> Edit) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        if !item.is_paragraph() {
            self.report("Select one text box first.");
            return;
        }
        let page = self.objects.page.get();
        let before: Vec<Item> = self
            .objects
            .items
            .borrow()
            .iter()
            .filter(|i| i.target != item.target)
            .cloned()
            .collect();
        if self.apply_pictures_edit(&[page], edit(page, item.target.index)) {
            self.select_new(page, &before);
        }
    }

    /// The keys while objects are selected. Gives whether the key was used.
    pub(super) fn object_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        use gdk::Key;
        if !self.objects.on.get() {
            return false;
        }
        let control = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        if mods.contains(gdk::ModifierType::ALT_MASK) {
            return false;
        }
        if control && !shift {
            match key.to_lower() {
                Key::a => self.select_all_objects(),
                Key::c => {
                    self.copy_objects(false);
                }
                Key::x => {
                    self.copy_objects(true);
                }
                Key::v => self.paste_objects(),
                Key::d => self.duplicate_objects(),
                _ => return false,
            }
            return true;
        }
        if control {
            return false;
        }
        // The arrows move by one point, with Shift by ten.
        let step = if shift { 10.0 } else { 1.0 };
        match key {
            Key::Escape => {
                self.clear_picture();
                if self.objects.crop.take().is_none() {
                    self.objects.chosen.borrow_mut().clear();
                }
                self.show_objects();
            }
            Key::Return | Key::KP_Enter if self.objects.crop.get().is_some() => self.apply_crop(),
            Key::Delete | Key::KP_Delete | Key::BackSpace => self.delete_objects(),
            Key::Left | Key::KP_Left => self.move_objects([-step, 0.0]),
            Key::Right | Key::KP_Right => self.move_objects([step, 0.0]),
            Key::Up | Key::KP_Up => self.move_objects([0.0, -step]),
            Key::Down | Key::KP_Down => self.move_objects([0.0, step]),
            _ => return false,
        }
        true
    }

    /// The pointer's name over page `index` while the object tool is on.
    pub(super) fn object_cursor(&self, index: usize, px: f64, py: f64) -> Option<&'static str> {
        if self.objects.page.get() != index {
            return None;
        }
        if let Some(crop) = self.objects.crop.get() {
            let per_point = self.per_point(index)?;
            return canvas::handle_at(crop, (px, py), per_point, REACH, false).map(Handle::cursor);
        }
        let items = self.chosen_items();
        if let Some(handle) = self.handle_for(&items, px, py) {
            return Some(handle.cursor());
        }
        items
            .iter()
            .any(|i| pictures::contains(i.rect, (px, py)))
            .then_some("move")
    }

    /// Draws the frames, handles and guide lines of the selection, in page pixels.
    pub(super) fn draw_objects(&self, width: f64, cr: &gtk::cairo::Context) {
        let Some((page_w, page_h)) = self.object_page_size() else {
            return;
        };
        let s = width / page_w;
        let accent = crate::ACCENT;
        let blue = (
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
        );
        let items = self.chosen_items();
        if let Some(crop) = self.objects.crop.get()
            && let Some(item) = items.first()
        {
            draw_crop(cr, item.rect.map(|v| v * s), crop.map(|v| v * s));
            return;
        }
        let drag = self.objects.drag.borrow();
        let shown: Vec<Rect> = match drag.as_ref() {
            Some(d) if matches!(d.action, Action::Move | Action::Resize(_)) => d.boxes.clone(),
            _ => items.iter().map(|i| i.rect).collect(),
        };
        let angle = drag.as_ref().map_or(0.0, |d| d.angle);
        for (n, rect) in shown.iter().enumerate() {
            let [x0, y0, x1, y1] = rect.map(|v| v * s);
            let _ = cr.save();
            if angle != 0.0 {
                let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
                cr.translate(cx, cy);
                cr.rotate(angle.to_radians());
                cr.translate(-cx, -cy);
            }
            cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            if drag
                .as_ref()
                .is_some_and(|d| !matches!(d.action, Action::Around))
            {
                cr.set_source_rgba(blue.0, blue.1, blue.2, 0.12);
                let _ = cr.fill_preserve();
            }
            cr.set_source_rgb(blue.0, blue.1, blue.2);
            // The anchor (the one the others are lined up to) has the whole, thick line.
            if n == 0 {
                cr.set_line_width(2.0);
            } else {
                cr.set_line_width(1.5);
                cr.set_dash(&[5.0, 3.0], 0.0);
            }
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
            let _ = cr.restore();
        }
        if drag.is_none()
            && let ([item], [rect]) = (items.as_slice(), shown.as_slice())
        {
            if can_turn(item) {
                let (x, y) = canvas::handle_point(*rect, Handle::Rotate, s);
                let (tx, ty) = canvas::handle_point(*rect, Handle::Top, s);
                cr.move_to(tx * s, ty * s);
                cr.line_to(x * s, y * s);
                cr.set_source_rgb(blue.0, blue.1, blue.2);
                cr.set_line_width(1.5);
                let _ = cr.stroke();
                cr.arc(x * s, y * s, 5.0, 0.0, std::f64::consts::TAU);
                cr.set_source_rgb(1.0, 1.0, 1.0);
                let _ = cr.fill_preserve();
                cr.set_source_rgb(blue.0, blue.1, blue.2);
                let _ = cr.stroke();
            }
            for &h in handles_of(item).iter().filter(|h| **h != Handle::Rotate) {
                let (x, y) = canvas::handle_point(*rect, h, s);
                draw_handle(cr, x * s, y * s, blue);
            }
        }
        let Some(d) = drag.as_ref() else { return };
        for line in &d.lines {
            let c = if line.is_user_guide { OWN_GUIDE } else { GUIDE };
            cr.set_source_rgb(c.0, c.1, c.2);
            cr.set_line_width(1.0);
            let at = (line.pos_pt * s).round() + 0.5;
            if line.horizontal {
                cr.move_to(line.span.0 * s, at);
                cr.line_to(line.span.1 * s, at);
            } else {
                cr.move_to(at, line.span.0 * s);
                cr.line_to(at, line.span.1 * s);
            }
            let _ = cr.stroke();
        }
        if matches!(d.action, Action::Around) {
            let r = pictures::normalized([d.start.0, d.start.1, d.now.0, d.now.1]);
            let r = [
                r[0].max(0.0),
                r[1].max(0.0),
                r[2].min(page_w),
                r[3].min(page_h),
            ];
            let [x0, y0, x1, y1] = r.map(|v| v * s);
            cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            cr.set_source_rgba(blue.0, blue.1, blue.2, 0.12);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(blue.0, blue.1, blue.2);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
    }

    /// The installed font to take for letters a document's own font lacks; `None`: the closest.
    pub fn set_fallback_font(&self, family: Option<String>) {
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            doc.session.set_fallback_font(family.clone());
        }
        self.objects.fallback.replace(family);
    }

    pub fn set_grid(&self, grid: GridConfig) {
        self.objects.grid.set(grid);
        self.redraw_marks();
    }

    /// Adds a guide to page `page`: a line across (or down) at `at` points that objects jump to.
    pub fn add_guide(&self, page: usize, horizontal: bool, at: f64) {
        let mut guides = self.objects.guides.borrow_mut();
        let own = guides.entry(page).or_default();
        if horizontal {
            own.horizontal.push(at);
        } else {
            own.vertical.push(at);
        }
        drop(guides);
        self.redraw_page_marks(page);
    }

    /// Takes the guides off one page, or off all of them.
    pub fn clear_guides(&self, page: Option<usize>) {
        match page {
            Some(p) => {
                self.objects.guides.borrow_mut().remove(&p);
            }
            None => self.objects.guides.borrow_mut().clear(),
        }
        self.redraw_marks();
    }

    /// Draws the grid and the guides of page `index`.
    pub(super) fn draw_grid(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let (w, h) = (f64::from(area.width()), f64::from(area.height()));
        let s = w / width_pt;
        let grid = self.objects.grid.get();
        if grid.visible {
            let [r, g, b] = grid.color_rgb;
            let subs = grid.subdivisions.max(1);
            let step = grid.spacing_pt / f64::from(subs);
            for (across, size) in [(false, w), (true, h)] {
                for n in 1..10_000_u32 {
                    let at = f64::from(n) * step * s;
                    if at >= size {
                        break;
                    }
                    let major = n % subs == 0;
                    // Lines closer than this only make the page grey.
                    if !major && step * s < 5.0 {
                        continue;
                    }
                    cr.set_source_rgba(r, g, b, if major { 0.45 } else { 0.18 });
                    cr.set_line_width(1.0);
                    let at = at.round() + 0.5;
                    if across {
                        cr.move_to(0.0, at);
                        cr.line_to(w, at);
                    } else {
                        cr.move_to(at, 0.0);
                        cr.line_to(at, h);
                    }
                    let _ = cr.stroke();
                }
            }
        }
        let mut own = self
            .objects
            .guides
            .borrow()
            .get(&index)
            .cloned()
            .unwrap_or_default();
        // The one being pulled out of a ruler now.
        if let Some((page, across, at)) = self.rulers.pulled.get()
            && page == index
        {
            if across {
                own.horizontal.push(at);
            } else {
                own.vertical.push(at);
            }
        }
        cr.set_source_rgb(OWN_GUIDE.0, OWN_GUIDE.1, OWN_GUIDE.2);
        cr.set_line_width(1.0);
        for y in &own.horizontal {
            cr.move_to(0.0, (y * s).round() + 0.5);
            cr.line_to(w, (y * s).round() + 0.5);
        }
        for x in &own.vertical {
            cr.move_to((x * s).round() + 0.5, 0.0);
            cr.line_to((x * s).round() + 0.5, h);
        }
        let _ = cr.stroke();
    }
}

/// A shape this thin (points) is a line lying flat or standing upright.
const FLAT: f64 = 6.0;

/// Whether this is a shape with no room between the handles of its two long sides: they lay on
/// its middle, so it could not be dragged to another place.
fn flat(item: &Item) -> bool {
    item.content == "shape" && (item.rect[2] - item.rect[0]).min(item.rect[3] - item.rect[1]) < FLAT
}

/// The handles an object has. A paragraph only gets a new width (its letters keep their size),
/// so it has them at its sides alone; something turned keeps its shape, so only its corners.
fn handles_of(item: &Item) -> &'static [Handle] {
    use Handle::{BottomLeft, BottomRight, Left, Right, Rotate, TopLeft, TopRight};
    if flat(item) {
        // Only its two ends can be pulled.
        let wide = item.rect[2] - item.rect[0] >= item.rect[3] - item.rect[1];
        return if wide {
            &[Left, Right, Rotate]
        } else {
            &[Handle::Top, Handle::Bottom, Rotate]
        };
    }
    match (item.is_paragraph(), item.turned) {
        (true, true) => &[Rotate],
        (true, false) => &[Left, Right, Rotate],
        (false, true) => &[TopLeft, TopRight, BottomLeft, BottomRight, Rotate],
        (false, false) => {
            const ALL: [Handle; 9] = [
                TopLeft,
                Handle::Top,
                TopRight,
                Right,
                BottomRight,
                Handle::Bottom,
                BottomLeft,
                Left,
                Rotate,
            ];
            &ALL
        }
    }
}

/// Everything but a text label added as one piece can be turned.
fn can_turn(item: &Item) -> bool {
    !(item.is_text() && !item.is_paragraph())
}

fn union(a: Rect, b: Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// How far two boxes are from being the same, in points.
pub(super) fn off_by(a: Rect, b: Rect) -> f64 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

/// Whether two texts have the same words, whatever rows they are on.
fn same_words(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.split_whitespace().eq(b.split_whitespace()),
        (None, None) => true,
        _ => false,
    }
}

fn draw_handle(cr: &gtk::cairo::Context, x: f64, y: f64, colour: (f64, f64, f64)) {
    cr.rectangle(x - 4.0, y - 4.0, 8.0, 8.0);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    let _ = cr.fill_preserve();
    cr.set_source_rgb(colour.0, colour.1, colour.2);
    cr.set_line_width(1.5);
    let _ = cr.stroke();
}

/// The picture's part that goes is darkened, the part that stays has a frame with handles.
fn draw_crop(cr: &gtk::cairo::Context, whole: Rect, keep: Rect) {
    let [x0, y0, x1, y1] = whole;
    let [a0, b0, a1, b1] = keep;
    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    cr.rectangle(a0, b0, a1 - a0, b1 - b0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
    let _ = cr.fill();
    cr.set_fill_rule(gtk::cairo::FillRule::Winding);
    cr.rectangle(a0, b0, a1 - a0, b1 - b0);
    cr.set_source_rgb(0.1, 0.1, 0.1);
    cr.set_line_width(1.5);
    let _ = cr.stroke();
    for h in Handle::RESIZE {
        let (x, y) = canvas::handle_point(keep, h, 1.0);
        draw_handle(cr, x, y, (0.1, 0.1, 0.1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_are_compared_and_joined() {
        assert_eq!(
            union([0.0, 5.0, 10.0, 20.0], [2.0, 1.0, 30.0, 9.0]),
            [0.0, 1.0, 30.0, 20.0]
        );
        assert_eq!(off_by([0.0; 4], [1.0, -1.0, 0.5, 0.0]), 2.5);
    }

    #[test]
    fn words_count_and_rows_do_not() {
        assert!(same_words(Some("one two\nthree"), Some("one\ntwo three")));
        assert!(!same_words(Some("one two"), Some("one")));
        assert!(!same_words(Some("one"), None));
    }
}
