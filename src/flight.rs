//! The page that flies from the library's preview card into the reader: a picture on a layer
//! above the whole window. The reader comes at once under it; the picture goes from the card
//! to where the reader shows that page, then fades out over the reader's own page.
//!
//! It first heads for an estimate of the page's place (the document is still being opened)
//! and turns towards the real place when the reader has laid the page out.
//!
//! Use: put `widget()` over the window's content, call `start` with the card's page, then
//! `estimate` with a guess of its place once the reader has a size, `land` with its real
//! place (`drawn`: the reader's page has its picture), and `end` if the document does not
//! open.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};

use crate::preview::{Rect, morph_rect};

/// How long the flight takes, in milliseconds, and how long the picture takes to fade out
/// once the reader's page is under it.
const FLY_MS: u32 = 260;
const FADE_MS: u32 = 120;
/// A turn towards the real place takes at least this long, so that it never jumps.
const TURN_MS: u32 = 140;
/// The picture goes away after this long even if the reader never shows the page.
const GIVE_UP: Duration = Duration::from_secs(4);

#[derive(Default)]
struct State {
    flying: bool,
    from: Option<Rect>,
    to: Option<Rect>,
    t: f64,
    /// The real place is known.
    landed: bool,
    /// Counts flights, so that what an old one left running does nothing.
    generation: u64,
}

impl State {
    /// Where the picture is: `t` (eased) of the way, or at `from` while it has nowhere to go.
    fn now(&self) -> Option<Rect> {
        let from = self.from?;
        Some(match self.to {
            Some(to) => morph_rect(from, to, ease(self.t)),
            None => from,
        })
    }
}

pub struct Flight {
    layer: gtk::Fixed,
    picture: gtk::Picture,
    state: RefCell<State>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    me: Weak<Flight>,
}

impl Flight {
    pub fn new() -> Rc<Flight> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Fill)
            .can_shrink(true)
            .build();
        let layer = gtk::Fixed::builder()
            .can_target(false)
            .visible(false)
            .build();
        layer.put(&picture, 0.0, 0.0);
        Rc::new_cyclic(|me| Flight {
            layer,
            picture,
            state: RefCell::default(),
            animation: RefCell::default(),
            me: me.clone(),
        })
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.layer.upcast_ref()
    }

    /// Whether a page is on its way.
    pub fn is_flying(&self) -> bool {
        self.state.borrow().flying
    }

    /// Shows `paintable` at `from`, in the coordinates of `widget()`, where it waits for a
    /// place to go to.
    pub fn start(&self, paintable: &gdk::Paintable, from: Rect) {
        if let Some(old) = self.animation.borrow_mut().take() {
            old.pause();
        }
        let generation = {
            let mut s = self.state.borrow_mut();
            s.generation += 1;
            *s = State {
                flying: true,
                from: Some(from),
                generation: s.generation,
                ..State::default()
            };
            s.generation
        };
        self.picture.set_paintable(Some(paintable));
        self.layer.set_opacity(1.0);
        self.layer.set_visible(true);
        self.apply();
        let me = self.me.clone();
        glib::timeout_add_local_once(GIVE_UP, move || {
            if let Some(flight) = me.upgrade()
                && flight.state.borrow().generation == generation
            {
                flight.end();
            }
        });
    }

    /// A guess of the page's place: the picture sets off towards it (only before the real
    /// place is known, and only once).
    pub fn estimate(&self, to: Rect) {
        let go = {
            let s = self.state.borrow();
            s.flying && !s.landed && s.to.is_none()
        };
        if go {
            self.head_for(to, FLY_MS);
        }
    }

    /// The page's real place is `to`; `drawn` says whether the reader's page has its picture
    /// (the flying one fades out over it only then). Called again until it is drawn.
    pub fn land(&self, to: Rect, drawn: bool) {
        let millis = {
            let mut s = self.state.borrow_mut();
            if !s.flying {
                return;
            }
            let first = !s.landed;
            s.landed = true;
            match s.to {
                _ if !first => None,
                None => Some(FLY_MS),
                Some(old) if old == to => None,
                // A turn: the rest of the time, but never too little.
                Some(_) => Some(((f64::from(FLY_MS) * (1.0 - s.t)).round() as u32).max(TURN_MS)),
            }
        };
        if let Some(millis) = millis {
            self.head_for(to, millis);
        }
        if drawn {
            self.fade_when_there();
        }
    }

    /// Sets off from where the picture is now towards `to`, arriving in `millis`.
    fn head_for(&self, to: Rect, millis: u32) {
        {
            let mut s = self.state.borrow_mut();
            let now = s.now();
            s.from = now;
            s.to = Some(to);
            s.t = 0.0;
        }
        self.run(millis);
    }

    /// Takes the picture away at once.
    pub fn end(&self) {
        {
            let mut s = self.state.borrow_mut();
            s.flying = false;
            s.generation += 1;
        }
        if let Some(old) = self.animation.borrow_mut().take() {
            old.pause();
        }
        self.layer.set_visible(false);
        self.picture.set_paintable(gdk::Paintable::NONE);
    }

    /// Puts the picture where it is now.
    fn apply(&self) {
        let Some(now) = self.state.borrow().now() else {
            return;
        };
        self.picture
            .set_size_request(now.w.round().max(1.0) as i32, now.h.round().max(1.0) as i32);
        self.layer
            .move_(&self.picture, now.x.round(), now.y.round());
    }

    /// Runs `t` from 0 to 1 in `millis`; the easing is applied in `State::now`.
    fn run(&self, millis: u32) {
        if let Some(old) = self.animation.borrow_mut().take() {
            old.pause();
        }
        let me = self.me.clone();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(flight) = me.upgrade() {
                flight.state.borrow_mut().t = value;
                flight.apply();
            }
        });
        let animation = adw::TimedAnimation::new(&self.layer, 0.0, 1.0, millis, target);
        animation.set_easing(adw::Easing::Linear);
        *self.animation.borrow_mut() = Some(animation.clone());
        animation.play();
    }

    /// Fades the picture out once it has arrived (now, or when the running move ends).
    fn fade_when_there(&self) {
        let generation = self.state.borrow().generation;
        let me = self.me.clone();
        let fade = move || {
            let Some(flight) = me.upgrade() else { return };
            if flight.state.borrow().generation != generation {
                return;
            }
            let me = flight.me.clone();
            let target = adw::CallbackAnimationTarget::new(move |value| {
                if let Some(flight) = me.upgrade() {
                    flight.layer.set_opacity(value);
                }
            });
            let animation = adw::TimedAnimation::new(&flight.layer, 1.0, 0.0, FADE_MS, target);
            let me = flight.me.clone();
            animation.connect_done(move |_| {
                if let Some(flight) = me.upgrade()
                    && flight.state.borrow().generation == generation
                {
                    flight.end();
                }
            });
            *flight.animation.borrow_mut() = Some(animation.clone());
            animation.play();
        };
        let running = self
            .animation
            .borrow()
            .as_ref()
            .filter(|a| a.state() == adw::AnimationState::Playing)
            .cloned();
        // Only once: the fade itself is the next animation.
        self.state.borrow_mut().flying = false;
        match running {
            Some(animation) => {
                animation.connect_done(move |_| fade());
            }
            None => fade(),
        }
    }
}

/// Fast at first, softly at the end, never past the end (as the card's own opening).
fn ease(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}
