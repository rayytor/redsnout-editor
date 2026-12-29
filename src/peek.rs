//! The arranger's enlarged page: resting the pointer on a page in the Organize Pages grid for
//! a moment grows that page, from the thumbnail's centre outwards, into a larger picture
//! floating above the grid, so it can be read without opening it. It is only a picture: it
//! takes no clicks (they go to the thumbnail under it), and it folds back into the thumbnail
//! as soon as the pointer leaves the thumbnail.
//!
//! It opens and closes like the library's preview card (`preview.rs`): the picture goes from
//! the thumbnail's rectangle to its own in one eased motion and back. At first it shows the
//! thumbnail's own small picture, scaled up; the sharp picture takes its place when it has
//! been drawn (`thumbs.rs` asks the page view for it).
//!
//! Use: make one `Peek`, put `widget()` in a `gtk::Overlay` above the grid, call `show` when
//! the pointer has rested on a thumbnail and `hide` when it leaves.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::gdk;

use crate::preview::{self, CLOSE_MS, EDGE, GROWTH, OPEN_MS, Rect};

/// How long the pointer must rest on a thumbnail before its page grows: the same wait as for
/// the library's covers, so that sweeping across the grid does not pop pages.
pub const HOVER_DELAY: Duration = Duration::from_millis(350);
/// The enlarged page's longer side is at least this long (in logical pixels), so that a small
/// thumbnail grows to a size that can be read.
const MIN_SIDE: f64 = 560.0;
/// When the grid leaves no room to make the page at least this much larger, it does not grow.
const MIN_GAIN: f64 = 1.2;

/// Where the enlarged page goes for a thumbnail at `thumb` in a grid `bounds` wide and high
/// (both in the grid's coordinates): the thumbnail's shape, `GROWTH` times its size or
/// `MIN_SIDE` on its longer side, whichever is larger, but never more than fits inside the
/// grid with an `EDGE` margin. It is centred on the thumbnail, and shifted only as far as
/// needed to stay inside. `None` when it could not be worth growing.
pub fn target(thumb: Rect, bounds: (f64, f64)) -> Option<Rect> {
    if !(thumb.w > 0.0 && thumb.h > 0.0) {
        return None;
    }
    let room_w = (bounds.0 - 2.0 * EDGE).max(1.0);
    let room_h = (bounds.1 - 2.0 * EDGE).max(1.0);
    let wanted = GROWTH.max(MIN_SIDE / thumb.w.max(thumb.h));
    let grow = wanted.min(room_w / thumb.w).min(room_h / thumb.h);
    if grow < MIN_GAIN {
        return None;
    }
    let (w, h) = ((thumb.w * grow).round(), (thumb.h * grow).round());
    let (cx, cy) = thumb.centre();
    let x = (cx - w / 2.0).clamp(EDGE, (bounds.0 - EDGE - w).max(EDGE));
    let y = (cy - h / 2.0).clamp(EDGE, (bounds.1 - EDGE - h).max(EDGE));
    Some(Rect::new(x.round(), y.round(), w, h))
}

#[derive(Default)]
struct State {
    open: bool,
    /// The page shown.
    page: Option<usize>,
    /// The thumbnail it grows from, and where it ends, in the layer's coordinates.
    from: Option<Rect>,
    to: Option<Rect>,
    /// How far open it is: 0 on the thumbnail, 1 in its place.
    t: f64,
    /// Counts the openings and closings, so a closing that was overtaken does not hide a
    /// newer opening.
    generation: u64,
}

pub struct Peek {
    /// The layer above the grid that holds the picture. It never takes input.
    layer: gtk::Fixed,
    frame: gtk::Box,
    shadow: gtk::Box,
    picture: gtk::Picture,
    state: RefCell<State>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    me: Weak<Peek>,
}

impl Peek {
    pub fn new() -> Rc<Peek> {
        let picture = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Fill)
            .hexpand(true)
            .vexpand(true)
            .can_target(false)
            .build();
        let frame = gtk::Box::builder()
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card"])
            .can_target(false)
            .visible(false)
            .build();
        frame.append(&picture);
        // The same shadow as the library's preview card.
        let shadow = gtk::Box::builder()
            .css_classes(["hover-shadow"])
            .can_target(false)
            .visible(false)
            .build();
        // Only a picture of what the thumbnail under it already says: screen readers skip it.
        // The layer itself stays on show (empty while closed), so that it always has the
        // grid's size to place the page in.
        let layer = gtk::Fixed::builder()
            .can_target(false)
            .can_focus(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        layer.put(&shadow, 0.0, 0.0);
        layer.put(&frame, 0.0, 0.0);
        Rc::new_cyclic(|me| Peek {
            layer,
            frame,
            shadow,
            picture,
            state: RefCell::default(),
            animation: RefCell::new(None),
            me: me.clone(),
        })
    }

    /// The layer, to be put in an overlay above the grid, filling it.
    pub fn widget(&self) -> &gtk::Widget {
        self.layer.upcast_ref()
    }

    /// The page shown, while it is open.
    pub fn page(&self) -> Option<usize> {
        let s = self.state.borrow();
        s.page.filter(|_| s.open)
    }

    /// Grows page `page` from its thumbnail at `thumb` (in the layer's coordinates), showing
    /// `small` (the thumbnail's picture) until the sharp one comes. Gives the width the
    /// enlarged page has, in logical pixels, or `None` when there is no room to grow it.
    pub fn show(&self, page: usize, thumb: Rect, small: Option<&gdk::Texture>) -> Option<f64> {
        let bounds = (
            f64::from(self.layer.width()),
            f64::from(self.layer.height()),
        );
        let to = target(thumb, bounds)?;
        {
            let mut s = self.state.borrow_mut();
            s.open = true;
            s.page = Some(page);
            s.from = Some(thumb);
            s.to = Some(to);
            s.t = 0.0;
            s.generation += 1;
        }
        self.picture.set_paintable(small);
        for part in [&self.frame, &self.shadow] {
            part.set_size_request(to.w as i32, to.h as i32);
        }
        self.apply();
        self.set_shown(true);
        self.run(0.0, 1.0, OPEN_MS);
        Some(to.w)
    }

    /// The sharp picture of `page` was drawn: it takes the place of the small one.
    pub fn sharp(&self, page: usize, texture: &gdk::Texture) {
        if self.page() == Some(page) {
            self.picture.set_paintable(Some(texture));
        }
    }

    /// Folds the page back into its thumbnail.
    pub fn hide(&self) {
        let (from, generation) = {
            let mut s = self.state.borrow_mut();
            if !s.open {
                return;
            }
            s.open = false;
            s.generation += 1;
            (s.t, s.generation)
        };
        self.run(from, 0.0, CLOSE_MS);
        if let Some(animation) = &*self.animation.borrow() {
            let me = self.me.clone();
            animation.connect_done(move |_| {
                if let Some(peek) = me.upgrade()
                    && peek.state.borrow().generation == generation
                {
                    peek.set_shown(false);
                }
            });
        }
    }

    /// Takes the page away at once: the thumbnails it came from have moved or are gone.
    pub fn hide_now(&self) {
        {
            let mut s = self.state.borrow_mut();
            s.open = false;
            s.generation += 1;
        }
        if let Some(animation) = self.animation.borrow_mut().take() {
            animation.pause();
        }
        self.set_shown(false);
    }

    fn set_shown(&self, shown: bool) {
        self.frame.set_visible(shown);
        self.shadow.set_visible(shown);
        if !shown {
            self.picture.set_paintable(None::<&gdk::Paintable>);
        }
    }

    /// Runs the opening (or, going back to 0, the closing). The easing only slows down, it
    /// never overshoots, as the library's preview card does.
    fn run(&self, from: f64, to: f64, millis: u32) {
        if let Some(old) = self.animation.borrow_mut().take() {
            old.pause();
        }
        let me = self.me.clone();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(peek) = me.upgrade() {
                peek.state.borrow_mut().t = value;
                peek.apply();
            }
        });
        let animation = adw::TimedAnimation::new(&self.layer, from, to, millis, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        *self.animation.borrow_mut() = Some(animation.clone());
        animation.play();
    }

    /// Puts the picture where `t` says: between the thumbnail and its place. The picture keeps
    /// its final size and is only moved and scaled, so no frame lays it out again.
    fn apply(&self) {
        let (from, to, t) = {
            let s = self.state.borrow();
            let (Some(from), Some(to)) = (s.from, s.to) else {
                return;
            };
            (from, to, s.t)
        };
        let now = preview::morph_rect(from, to, t);
        let transform = gtk::gsk::Transform::new()
            .translate(&gtk::graphene::Point::new(now.x as f32, now.y as f32))
            .scale((now.w / to.w) as f32, (now.h / to.h) as f32);
        for part in [&self.frame, &self.shadow] {
            self.layer.set_child_transform(part, Some(&transform));
        }
        self.shadow.set_opacity(t.clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: (f64, f64) = (1200.0, 800.0);

    fn inside(r: Rect, bounds: (f64, f64)) -> bool {
        r.x >= EDGE - 0.5
            && r.y >= EDGE - 0.5
            && r.x + r.w <= bounds.0 - EDGE + 0.5
            && r.y + r.h <= bounds.1 - EDGE + 0.5
    }

    #[test]
    fn a_page_in_the_middle_grows_around_its_centre() {
        let thumb = Rect::new(500.0, 300.0, 200.0, 283.0);
        let r = target(thumb, GRID).unwrap();
        // 1.75 times the thumbnail would be 350 wide; at least 560 on the longer side wins.
        assert!((r.h - 560.0).abs() <= 1.0, "{r:?}");
        assert!((r.w / r.h - 200.0 / 283.0).abs() < 0.01);
        let (cx, cy) = r.centre();
        assert!(
            (cx - 600.0).abs() <= 1.0 && (cy - 441.5).abs() <= 1.0,
            "{r:?}"
        );
    }

    #[test]
    fn a_large_thumbnail_grows_by_the_growth_factor() {
        // 360 wide: 1.75 times it is already more than the least size.
        let thumb = Rect::new(400.0, 300.0, 360.0, 260.0);
        let r = target(thumb, (2000.0, 1500.0)).unwrap();
        assert!((r.w - 360.0 * GROWTH).abs() <= 1.0, "{r:?}");
        assert!((r.h - 260.0 * GROWTH).abs() <= 1.0, "{r:?}");
    }

    #[test]
    fn a_page_at_an_edge_is_shifted_only_as_far_as_needed() {
        // At the right edge and the bottom: it stays inside, keeping its size.
        let thumb = Rect::new(1080.0, 600.0, 110.0, 155.0);
        let r = target(thumb, GRID).unwrap();
        assert!(inside(r, GRID), "{r:?}");
        assert!((r.x + r.w - (GRID.0 - EDGE)).abs() <= 1.0, "{r:?}");
        assert!((r.y + r.h - (GRID.1 - EDGE)).abs() <= 1.0, "{r:?}");
        // At the top left, likewise.
        let r = target(Rect::new(0.0, -40.0, 110.0, 155.0), GRID).unwrap();
        assert!(inside(r, GRID) && r.x == EDGE && r.y == EDGE, "{r:?}");
    }

    #[test]
    fn every_thumbnail_position_stays_inside() {
        for x in (-100..1250).step_by(50) {
            for y in (-150..850).step_by(50) {
                let thumb = Rect::new(f64::from(x), f64::from(y), 150.0, 212.0);
                let r = target(thumb, GRID).unwrap();
                assert!(inside(r, GRID), "{thumb:?} -> {r:?}");
            }
        }
    }

    #[test]
    fn a_short_grid_shrinks_the_page_to_fit() {
        let r = target(Rect::new(100.0, 50.0, 200.0, 283.0), (1200.0, 450.0)).unwrap();
        assert!((r.h - (450.0 - 2.0 * EDGE)).abs() <= 1.0, "{r:?}");
        assert!(inside(r, (1200.0, 450.0)));
    }

    #[test]
    fn no_room_to_grow_means_no_enlarged_page() {
        // The largest thumbnail in a grid hardly taller than it.
        assert_eq!(
            target(Rect::new(10.0, 10.0, 480.0, 679.0), (1200.0, 760.0)),
            None
        );
        assert_eq!(target(Rect::new(10.0, 10.0, 0.0, 0.0), GRID), None);
    }
}
