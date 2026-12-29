//! Zooming by hand: Ctrl and the mouse wheel, Ctrl and two fingers on a touchpad, a pinch on a
//! touchpad, or two fingers on a touch screen (a smart board). The zoom follows the hand at
//! once and keeps the spot under the pointer, or between the fingers, where it is; a wheel
//! notch glides to its size instead of jumping. Meanwhile the pages' pictures are only
//! stretched; they are drawn sharp at the new size once the zoom has rested for a moment.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::{MAX_ZOOM, MIN_ZOOM, PageView, ZOOM_STEP, Zoom};

/// How long one wheel notch's zoom takes to glide to its size, in microseconds.
const GLIDE_TIME: f64 = 200_000.0;
/// How long the zoom must rest before the pages are drawn sharp at the new size.
const SETTLE_TIME: std::time::Duration = std::time::Duration::from_millis(150);
/// Pixels of smooth scrolling (a touchpad) that double or halve the zoom.
const PIXELS_PER_DOUBLING: f64 = 250.0;

/// A place in the window before a zoom, and where it is to be after it, in pixels.
type Spot = ((f64, f64), (f64, f64));

/// What a zoom by hand needs to remember between events.
#[derive(Default)]
pub(super) struct HandZoom {
    /// A zoom by hand is under way: the pages are stretched, not drawn again (see
    /// `request_pages`).
    pub(super) active: Cell<bool>,
    /// For the next layout: a spot in the window before the zoom, and where in the window
    /// that same spot of the page is to be after it, in the scroller's pixels.
    pub(super) spot: Cell<Option<Spot>>,
    /// The spot of the page that the zoom keeps under the pointer (or the fingers) while the
    /// gesture lasts. It is kept from frame to frame and not taken again from the window:
    /// pages smaller than the window are centred, which moves the spot away from the pointer
    /// for a while, and it must come back once the pages are larger.
    pub(super) held: Cell<Option<Held>>,
    /// Runs out when the zoom has rested: then the pages are drawn sharp.
    settle: RefCell<Option<glib::SourceId>>,
    /// A wheel notch's zoom gliding to its size.
    glide: RefCell<Option<Glide>>,
    /// Where the mouse pointer is over the pages, in the scroller's pixels.
    pointer: Cell<Option<(f64, f64)>>,
    /// The fingers on the touch screen, and where each is in the scroller's pixels.
    touches: RefCell<Vec<(gdk::EventSequence, (f64, f64))>>,
    /// A pinch going on (two fingers on the touch screen, or a pinch on the touchpad).
    pinch: Cell<Option<Pinch>>,
    /// The fingers on the touch screen now made a pinch: none of them is a tap when lifted,
    /// and a finger left down after the pinch does nothing else (scroll, select) until all
    /// are lifted.
    pinched: Cell<bool>,
}

#[derive(Clone, Copy)]
struct Pinch {
    /// The zoom when the pinch began.
    factor: f64,
    /// The fingers' distance when it began, in pixels (unused for the touchpad, which gives
    /// the scale itself).
    distance: f64,
    /// Where the fingers' middle (or the pointer) was last.
    middle: (f64, f64),
}

/// A spot of the page held in place during a zoom by hand.
#[derive(Clone, Copy, Debug)]
pub(super) struct Held {
    /// In the scrolling view, the page the spot is on; `None` in the other views, where the
    /// spot is on the pages shown.
    pub(super) page: Option<usize>,
    /// Where on the page (or the pages shown) the spot is, as fractions of the width and the
    /// height (outside 0 to 1 beyond their edges).
    pub(super) fraction: (f64, f64),
    /// Where in the window the spot is meant to be now.
    pub(super) at: (f64, f64),
}

struct Glide {
    from: f64,
    to: f64,
    /// The frame clock's time when it started, in microseconds.
    start: i64,
    /// The spot that stays in place.
    at: (f64, f64),
    tick: Option<gtk::TickCallbackId>,
}

impl PageView {
    /// Listens to the wheel, the touchpad and the touch screen for zooming.
    pub(super) fn set_up_hand_zoom(&self) {
        let motion = gtk::EventControllerMotion::new();
        let me = self.me.clone();
        motion.connect_motion(move |_, x, y| {
            if let Some(v) = me.upgrade() {
                v.hand_zoom.pointer.set(Some((x, y)));
            }
        });
        let me = self.me.clone();
        motion.connect_leave(move |_| {
            if let Some(v) = me.upgrade() {
                v.hand_zoom.pointer.set(None);
            }
        });
        self.scroller.add_controller(motion);

        // Ctrl and the wheel, or Ctrl and two fingers on a touchpad.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        wheel.connect_scroll(move |wheel, _, dy| {
            let ctrl = wheel
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK);
            let Some(v) = me.upgrade().filter(|v| ctrl && v.has_document()) else {
                return glib::Propagation::Proceed;
            };
            if dy != 0.0 {
                let at = v
                    .hand_zoom
                    .pointer
                    .get()
                    .unwrap_or_else(|| v.window_middle());
                if wheel.unit() == gdk::ScrollUnit::Wheel {
                    v.glide_by(-dy, at);
                } else {
                    v.stop_glide();
                    let factor = v.factor.get() * (-dy / PIXELS_PER_DOUBLING).exp2();
                    v.zoom_by_hand(factor, at, at);
                }
            }
            glib::Propagation::Stop
        });
        self.scroller.add_controller(wheel);

        // Two fingers: a pinch on a touch screen or a touchpad. GTK's own pinch gesture is no
        // use on the touch screen: the page takes the first finger as a click the moment it
        // lands, and the gesture then never sees two. This listener sees every finger before
        // the pages do, and takes over once a second one lands.
        let fingers = gtk::EventControllerLegacy::new();
        fingers.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        fingers.connect_event(move |_, event| match me.upgrade() {
            Some(v) => v.finger_event(event),
            None => glib::Propagation::Proceed,
        });
        self.scroller.add_controller(fingers);
    }

    /// A touch-screen or touchpad-pinch event, before the pages see it. Returns whether it is
    /// taken (the pages then never see it).
    fn finger_event(&self, event: &gdk::Event) -> glib::Propagation {
        use gdk::EventType::{TouchBegin, TouchCancel, TouchEnd, TouchUpdate, TouchpadPinch};
        let kind = event.event_type();
        if kind == TouchpadPinch {
            return self.touchpad_pinch(event);
        }
        if !matches!(kind, TouchBegin | TouchUpdate | TouchEnd | TouchCancel) {
            return glib::Propagation::Proceed;
        }
        let sequence = event.event_sequence();
        let at = self.event_point(event);
        let mut touches = self.hand_zoom.touches.borrow_mut();
        let index = touches.iter().position(|(s, _)| *s == sequence);
        match (kind, index, at) {
            (TouchBegin, None, Some(at)) => {
                if touches.is_empty() {
                    self.hand_zoom.pinched.set(false);
                }
                touches.push((sequence, at));
            }
            (TouchUpdate, Some(i), Some(at)) => touches[i].1 = at,
            (TouchEnd | TouchCancel, Some(i), _) => {
                touches.remove(i);
            }
            _ => {}
        }
        let two = (touches.len() >= 2).then(|| (touches[0].1, touches[1].1));
        drop(touches);
        // A lifted finger always goes on to the pages and the scrolling area: their gestures
        // follow one finger each and wait for it to be lifted before they take another.
        let lifted = matches!(kind, TouchEnd | TouchCancel);
        let pinching = self.hand_zoom.pinch.get();
        let taken = match (two, pinching) {
            // A second finger: the pinch begins.
            (Some((a, b)), None) if kind == TouchBegin && self.has_document() => {
                self.stop_glide();
                // The first finger's touch may have put the caret in a paragraph.
                self.stop_editing();
                self.hand_zoom.pinched.set(true);
                self.hand_zoom.pinch.set(Some(Pinch {
                    factor: self.factor.get(),
                    distance: distance(a, b).max(1.0),
                    middle: middle(a, b),
                }));
                true
            }
            (Some((a, b)), Some(pinch)) => {
                if kind == TouchUpdate {
                    let now = middle(a, b);
                    self.hand_zoom.pinch.set(Some(Pinch {
                        middle: now,
                        ..pinch
                    }));
                    let factor = pinch.factor * distance(a, b) / pinch.distance;
                    self.zoom_by_hand(factor, pinch.middle, now);
                }
                true
            }
            // A finger of the pinch was lifted: the pinch ends.
            (None, Some(_)) => {
                self.hand_zoom.pinch.set(None);
                true
            }
            _ => self.hand_zoom.pinched.get(),
        };
        if taken && !lifted {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    }

    /// Whether the fingers on the touch screen made a pinch: a finger of it lifted is no tap.
    pub(super) fn touch_pinched(&self) -> bool {
        self.hand_zoom.pinched.get()
    }

    /// A pinch on the touchpad: the spot under the pointer stays in place.
    fn touchpad_pinch(&self, event: &gdk::Event) -> glib::Propagation {
        let Some(pinch) = event.downcast_ref::<gdk::TouchpadEvent>() else {
            return glib::Propagation::Proceed;
        };
        if !self.has_document() {
            return glib::Propagation::Proceed;
        }
        let at = self
            .event_point(event)
            .unwrap_or_else(|| self.window_middle());
        match pinch.gesture_phase() {
            gdk::TouchpadGesturePhase::Begin => {
                self.stop_glide();
                self.hand_zoom.pinch.set(Some(Pinch {
                    factor: self.factor.get(),
                    distance: 1.0,
                    middle: at,
                }));
            }
            gdk::TouchpadGesturePhase::Update => {
                if let Some(start) = self.hand_zoom.pinch.get() {
                    self.zoom_by_hand(start.factor * pinch.pinch_scale(), at, at);
                }
            }
            _ => self.hand_zoom.pinch.set(None),
        }
        glib::Propagation::Stop
    }

    /// Where `event` happened, in the scroller's pixels.
    fn event_point(&self, event: &gdk::Event) -> Option<(f64, f64)> {
        let (x, y) = event.position()?;
        let native = self.scroller.native()?;
        let (dx, dy) = native.surface_transform();
        let point = native.compute_point(
            &self.scroller,
            &gtk::graphene::Point::new((x - dx) as f32, (y - dy) as f32),
        )?;
        Some((f64::from(point.x()), f64::from(point.y())))
    }

    /// The middle of the window part that shows the pages, in the scroller's pixels.
    fn window_middle(&self) -> (f64, f64) {
        (
            f64::from(self.scroller.width()) / 2.0,
            f64::from(self.scroller.height()) / 2.0,
        )
    }

    /// Zooms to `factor` at once: the spot at `before` in the window comes to `after`. The
    /// pages are drawn sharp once the zoom has rested.
    fn zoom_by_hand(&self, factor: f64, before: (f64, f64), after: (f64, f64)) {
        let _t = crate::trace::timed("zoom_by_hand");
        let factor = factor.clamp(MIN_ZOOM, MAX_ZOOM);
        if !self.hand_zoom.active.replace(true) {
            self.stop_editing();
            self.reveal.set(None);
        }
        self.jump.set(None);
        self.zoom.set(Zoom::Manual(factor));
        self.hand_zoom.spot.set(Some((before, after)));
        self.layout();
        self.hand_zoom.spot.set(None);
        self.settle_later();
    }

    /// Adds `notches` wheel notches (positive: larger) to the zoom, which glides there with the
    /// spot at `at` kept in place.
    fn glide_by(&self, notches: f64, at: (f64, f64)) {
        let now = self
            .scroller
            .frame_clock()
            .map_or_else(glib::monotonic_time, |c| c.frame_time());
        let mut glide = self.hand_zoom.glide.borrow_mut();
        let aim = glide.as_ref().map_or(self.factor.get(), |g| g.to);
        let to = (aim * ZOOM_STEP.powf(notches)).clamp(MIN_ZOOM, MAX_ZOOM);
        let tick = glide.as_mut().and_then(|g| g.tick.take()).or_else(|| {
            let me = self.me.clone();
            Some(
                self.scroller
                    .add_tick_callback(move |_, clock| match me.upgrade() {
                        Some(v) if v.glide_frame(clock.frame_time()) => glib::ControlFlow::Continue,
                        _ => glib::ControlFlow::Break,
                    }),
            )
        });
        *glide = Some(Glide {
            from: self.factor.get(),
            to,
            start: now,
            at,
            tick,
        });
    }

    /// One frame of the glide, at frame time `now`. Returns whether it goes on.
    fn glide_frame(&self, now: i64) -> bool {
        let step = {
            let mut glide = self.hand_zoom.glide.borrow_mut();
            let Some(g) = glide.as_mut() else {
                return false;
            };
            let t = ((now - g.start) as f64 / GLIDE_TIME).clamp(0.0, 1.0);
            let factor = glide_factor(g.from, g.to, t);
            let at = g.at;
            if t >= 1.0 {
                // The tick callback ends itself by returning `Break`.
                g.tick.take();
                *glide = None;
            }
            (factor, at, t < 1.0)
        };
        let (factor, at, more) = step;
        self.zoom_by_hand(factor, at, at);
        more
    }

    /// Stops a glide where it is.
    fn stop_glide(&self) {
        if let Some(tick) = self
            .hand_zoom
            .glide
            .borrow_mut()
            .take()
            .and_then(|mut g| g.tick.take())
        {
            tick.remove();
        }
    }

    /// Draws the pages sharp once the zoom has rested for `SETTLE_TIME`.
    fn settle_later(&self) {
        if let Some(old) = self.hand_zoom.settle.take() {
            old.remove();
        }
        let me = self.me.clone();
        let id = glib::timeout_add_local_once(SETTLE_TIME, move || {
            if let Some(v) = me.upgrade() {
                v.hand_zoom.settle.take();
                v.hand_zoom.active.set(false);
                v.hand_zoom.held.set(None);
                v.request_pages();
            }
        });
        self.hand_zoom.settle.replace(Some(id));
    }

    /// Ends a zoom by hand at once (another zoom was chosen): the pages are drawn at the size
    /// of the zoom that follows.
    pub(super) fn end_hand_zoom(&self) {
        self.stop_glide();
        if let Some(old) = self.hand_zoom.settle.take() {
            old.remove();
        }
        self.hand_zoom.active.set(false);
        self.hand_zoom.held.set(None);
    }
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn middle(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
}

/// The zoom a glide from `from` to `to` has reached at `t` (0 to 1 of its time): quick at
/// first, slowing down at the end, and even to the eye (each step multiplies the size).
fn glide_factor(from: f64, to: f64, t: f64) -> f64 {
    let eased = 1.0 - (1.0 - t).powi(3);
    from * (to / from).powf(eased)
}

/// How far along a stretch of the content, which starts at `stretch.0` and is `stretch.1`
/// long, the spot `at` pixels into the window is, with the window scrolled to `value`.
pub(super) fn fraction_at(value: f64, at: f64, stretch: (f64, f64)) -> f64 {
    (value + at - stretch.0) / stretch.1.max(1.0)
}

/// Where to scroll so that the spot `fraction` along the stretch (start, length) is `at`
/// pixels into the window.
pub(super) fn scroll_for(fraction: f64, at: f64, stretch: (f64, f64)) -> f64 {
    stretch.0 + fraction * stretch.1 - at
}

/// Where content `len` long, with margins `lead` before and `tail` after it, starts in a
/// window `view` long that centres it when it is shorter than the window.
pub(super) fn centred_start(view: f64, len: f64, lead: f64, tail: f64) -> f64 {
    ((view - (lead + len + tail)) / 2.0).max(0.0) + lead
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glide_starts_and_ends_where_asked() {
        assert!((glide_factor(1.0, 2.0, 0.0) - 1.0).abs() < 1e-9);
        assert!((glide_factor(1.0, 2.0, 1.0) - 2.0).abs() < 1e-9);
        // Most of the way already halfway through: it slows down at the end.
        let half = glide_factor(1.0, 2.0, 0.5);
        assert!(half > 1.7 && half < 2.0, "{half}");
    }

    #[test]
    fn the_spot_under_the_pointer_stays() {
        // A page 100 pixels from the top, 1000 long, doubles in size: the spot 300 pixels
        // into the window (200 into the page) is then 400 into the page.
        let fraction = fraction_at(0.0, 300.0, (100.0, 1000.0));
        assert!((fraction - 0.2).abs() < 1e-9);
        assert!((scroll_for(fraction, 300.0, (100.0, 2000.0)) - 200.0).abs() < 1e-9);
        // Scrolled 500 down, the spot 50 into the window is 450 into the page; doubled, 900.
        let fraction = fraction_at(500.0, 50.0, (100.0, 1000.0));
        assert!((scroll_for(fraction, 50.0, (100.0, 2000.0)) + 50.0 - 1000.0).abs() < 1e-9);
        // Fingers that move 30 pixels down move the page with them.
        assert!((scroll_for(fraction, 80.0, (100.0, 1000.0)) - 470.0).abs() < 1e-9);
    }

    #[test]
    fn short_content_is_centred() {
        // (1000 - 424) / 2 = 288 pixels each side, then the 12-pixel margin.
        assert_eq!(centred_start(1000.0, 400.0, 12.0, 12.0), 300.0);
        assert_eq!(centred_start(300.0, 400.0, 12.0, 12.0), 12.0);
    }
}
