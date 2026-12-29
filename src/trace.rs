//! A timing log for finding what makes the window slow. It is off, and costs nothing, unless
//! the environment variable `REDSNOUT_TRACE` is set; then each line printed says how many
//! milliseconds after the start it was written and what happened (or how long a step took).

use std::sync::OnceLock;
use std::time::{Duration, Instant};

static START: OnceLock<Option<Instant>> = OnceLock::new();

fn start() -> Option<Instant> {
    *START.get_or_init(|| std::env::var_os("REDSNOUT_TRACE").map(|_| Instant::now()))
}

/// Whether the timing log is on.
pub fn on() -> bool {
    start().is_some()
}

/// Writes one line to the timing log.
pub fn note(what: &str) {
    if let Some(start) = start() {
        eprintln!(
            "trace {:9.1} {what}",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// A step being timed: when it is dropped, the log says how long it took.
pub struct Timed {
    name: &'static str,
    started: Instant,
}

/// Starts timing a step of the window's own thread; `None` while the log is off.
pub fn timed(name: &'static str) -> Option<Timed> {
    on().then(|| Timed {
        name,
        started: Instant::now(),
    })
}

impl Drop for Timed {
    fn drop(&mut self) {
        let took = self.started.elapsed();
        // Steps under a fifth of a millisecond are not what makes anything slow.
        if took >= Duration::from_micros(200) {
            note(&format!(
                "{} took {:.1} ms",
                self.name,
                took.as_secs_f64() * 1000.0
            ));
        }
    }
}

/// While the log is on: says whenever the window's own thread was held up for longer than one
/// screen refresh (it looks every two milliseconds how long ago it last looked), and how long
/// each frame of `widget`'s window took to lay out and draw.
pub fn watch(widget: &impl gtk::prelude::IsA<gtk::Widget>) {
    use gtk::prelude::*;
    if !on() {
        return;
    }
    let mut last = Instant::now();
    gtk::glib::timeout_add_local(Duration::from_millis(2), move || {
        let gap = last.elapsed();
        if gap > Duration::from_millis(18) {
            note(&format!(
                "STALL the window did nothing else for {:.0} ms",
                gap.as_secs_f64() * 1000.0
            ));
        }
        last = Instant::now();
        gtk::glib::ControlFlow::Continue
    });
    let Some(clock) = widget.as_ref().frame_clock() else {
        note("no frame clock to watch");
        return;
    };
    let began = std::rc::Rc::new(std::cell::Cell::new(Instant::now()));
    let at = began.clone();
    clock.connect_before_paint(move |_| at.set(Instant::now()));
    clock.connect_after_paint(move |_| {
        let took = began.get().elapsed();
        note(&format!("frame {:.1} ms", took.as_secs_f64() * 1000.0));
    });
}
