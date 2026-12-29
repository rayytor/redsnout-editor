//! The rulers along the top and the left of the pages, and the guides pulled out of them.

use super::*;
use crate::canvas::RulerUnit;

/// How wide a ruler is, in screen pixels.
const WIDE: i32 = 20;

/// The two rulers. Their numbers count from the top left corner of the page in view.
pub(super) struct Rulers {
    pub top: gtk::DrawingArea,
    pub left: gtk::DrawingArea,
    corner: gtk::Box,
    unit: Cell<RulerUnit>,
    /// The guide being pulled out: its page, whether it lies across, and where (points).
    pub pulled: Cell<Option<(usize, bool, f64)>>,
}

impl Rulers {
    pub fn new() -> Self {
        let ruler = |label: &str| {
            let area = gtk::DrawingArea::builder().visible(false).build();
            area.update_property(&[gtk::accessible::Property::Label(label)]);
            area.set_tooltip_text(Some("Drag onto the page to place a guide"));
            area
        };
        let top = ruler("Ruler across");
        top.set_content_height(WIDE);
        top.set_hexpand(true);
        let left = ruler("Ruler down");
        left.set_content_width(WIDE);
        left.set_vexpand(true);
        let corner = gtk::Box::builder()
            .width_request(WIDE)
            .height_request(WIDE)
            .visible(false)
            .build();
        Self {
            top,
            left,
            corner,
            unit: Cell::new(RulerUnit::default()),
            pulled: Cell::new(None),
        }
    }

    /// `pages` with the rulers along it.
    pub fn around(&self, pages: &gtk::ScrolledWindow) -> gtk::Grid {
        pages.set_hexpand(true);
        pages.set_vexpand(true);
        let grid = gtk::Grid::new();
        grid.attach(&self.corner, 0, 0, 1, 1);
        grid.attach(&self.top, 1, 0, 1, 1);
        grid.attach(&self.left, 0, 1, 1, 1);
        grid.attach(pages, 1, 1, 1, 1);
        grid
    }
}

impl PageView {
    pub fn show_rulers(&self, show: bool) {
        self.rulers.top.set_visible(show);
        self.rulers.left.set_visible(show);
        self.rulers.corner.set_visible(show);
    }

    pub fn set_ruler_unit(&self, unit: RulerUnit) {
        self.rulers.unit.set(unit);
        self.redraw_rulers();
    }

    pub(super) fn redraw_rulers(&self) {
        if self.rulers.top.is_visible() {
            self.rulers.top.queue_draw();
            self.rulers.left.queue_draw();
        }
    }

    pub(super) fn set_up_rulers(&self) {
        for (area, across) in [(&self.rulers.top, true), (&self.rulers.left, false)] {
            let me = self.me.clone();
            area.set_draw_func(move |area, cr, w, h| {
                if let Some(view) = me.upgrade() {
                    view.draw_ruler(area, cr, (f64::from(w), f64::from(h)), across);
                }
            });
            let drag = gtk::GestureDrag::new();
            let me = self.me.clone();
            drag.connect_drag_update(move |gesture, dx, dy| {
                if let (Some(view), Some((x, y)), Some(area)) =
                    (me.upgrade(), gesture.start_point(), gesture.widget())
                {
                    view.pull_guide(&area, x + dx, y + dy, across);
                }
            });
            let me = self.me.clone();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(view) = me.upgrade()
                    && let Some((page, across, at)) = view.rulers.pulled.take()
                {
                    view.add_guide(page, across, at);
                }
            });
            area.add_controller(drag);
        }
        for adjustment in [self.scroller.hadjustment(), self.scroller.vadjustment()] {
            let me = self.me.clone();
            adjustment.connect_value_changed(move |_| {
                if let Some(view) = me.upgrade() {
                    view.redraw_rulers();
                }
            });
            let me = self.me.clone();
            adjustment.connect_changed(move |_| {
                if let Some(view) = me.upgrade() {
                    view.redraw_rulers();
                }
            });
        }
    }

    /// The pointer pulls a guide out of a ruler: it is shown where it would lie. Over no page
    /// there is none, so letting go on the ruler places nothing.
    fn pull_guide(&self, area: &gtk::Widget, x: f64, y: f64, across: bool) {
        let before = self.rulers.pulled.take();
        let point = gtk::graphene::Point::new(x as f32, y as f32);
        let over = area
            .compute_point(&self.scroller, &point)
            .map(|p| (f64::from(p.x()), f64::from(p.y())))
            .filter(|p| p.0 >= 0.0 && p.1 >= 0.0);
        if let Some((page, px, py)) = over.and_then(|p| self.page_under_pointer(Some(p)))
            && let Some((w, h)) = self.with_page(page, |p| (p.width_pt, p.height_pt))
        {
            let (at, end) = if across { (py, h) } else { (px, w) };
            if (0.0..=end).contains(&at) {
                self.rulers.pulled.set(Some((page, across, at)));
                self.redraw_page_marks(page);
            }
        }
        if let Some((page, ..)) = before {
            self.redraw_page_marks(page);
        }
    }

    fn with_page<T>(&self, page: usize, f: impl FnOnce(&Page) -> T) -> Option<T> {
        self.doc.borrow().as_ref()?.pages.get(page).map(f)
    }

    fn draw_ruler(
        &self,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
        (w, h): (f64, f64),
        across: bool,
    ) {
        let Some((start, per_point)) = self
            .with_page(self.current_page(), |p| {
                let b = p.overlay.compute_bounds(area)?;
                let start = if across { b.x() } else { b.y() };
                Some((f64::from(start), f64::from(b.width()) / p.width_pt))
            })
            .flatten()
        else {
            return;
        };
        if per_point <= 0.0 {
            return;
        }
        let ink = area.color();
        let paint = |alpha: f64| {
            cr.set_source_rgba(
                f64::from(ink.red()),
                f64::from(ink.green()),
                f64::from(ink.blue()),
                alpha,
            );
        };
        let unit = self.rulers.unit.get();
        let (step, parts) = unit.tick_layout(per_point);
        let small = unit.to_points(step) * per_point / f64::from(parts.max(1));
        let length = if across { w } else { h };
        let first = (-start / small).floor() as i64;
        let last = ((length - start) / small).ceil() as i64;
        let wide = f64::from(WIDE);
        cr.set_font_size(9.0);
        cr.set_line_width(1.0);
        for n in first..=last {
            let at = (start + n as f64 * small).round() + 0.5;
            let long = n.rem_euclid(i64::from(parts.max(1))) == 0;
            let from = if long { 4.0 } else { wide - 5.0 };
            paint(if long { 0.5 } else { 0.3 });
            if across {
                cr.move_to(at, from);
                cr.line_to(at, wide);
            } else {
                cr.move_to(from, at);
                cr.line_to(wide, at);
            }
            let _ = cr.stroke();
            if long {
                let value = n as f64 / f64::from(parts.max(1)) * step;
                let label = format!("{}", (value * 100.0).round() / 100.0);
                paint(0.8);
                let _ = cr.save();
                if across {
                    cr.move_to(at + 3.0, 11.0);
                } else {
                    // Read from below, so that long numbers fit beside the line.
                    cr.move_to(11.0, at - 3.0);
                    cr.rotate(-std::f64::consts::FRAC_PI_2);
                }
                let _ = cr.show_text(&label);
                let _ = cr.restore();
            }
        }
    }
}
