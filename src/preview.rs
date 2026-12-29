//! The preview card of the library: hovering a cover for a moment grows it, from the cover's
//! centre outwards in all directions, into a larger card on top of the grid. The card is the
//! document's page (which the mouse wheel scrolls through without opening the document) and,
//! beside it, a panel with the document's name, a pencil button and its properties. The pencil
//! turns the same panel into the property editor (`propedit`), in place and at the same size.
//!
//! The card opens in one motion: the page picture goes from the cover's rectangle to its own
//! final rectangle (each of position, width and height moves in one eased step), showing at
//! first exactly what the cover shows and unfolding to the whole page on the way. The final
//! rectangle has the shape of the page the card shows (the page the document was left on,
//! which may not be the cover's), so the card does not change its shape when that page
//! arrives.
//!
//! The pages are drawn by the engine on a background thread of this module (one document at
//! a time, newest request wins), so the window never waits for a page.
//!
//! Use: make one `Preview`, put `widget()` in a `gtk::Overlay` above the grid, call `show`
//! when the pointer rests on a cover and `hide` when it leaves the card.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};
use pdfcraft_engine::Session;
use pdfcraft_render::{OpenError, RenderRequest, RenderedPage};

use crate::propedit;
use crate::props::{self, Passwords, Properties};
use crate::settings::{CoverChoice, Settings};

/// How much larger than the cover the page is shown: the page is fitted into a box this
/// many times the cover's size, with the cover's centre as its centre.
pub(crate) const GROWTH: f64 = 1.75;
/// The gap between the page and the panel.
const GAP: f64 = 10.0;
/// The width of the side panel, in both its read-only and its editing form, and the least it
/// is worth showing.
const PANEL_WIDTH: f64 = 320.0;
const MIN_PANEL: f64 = 200.0;
/// The panel's height, for every document and in both modes (less only when the window is
/// too short). A picture shorter than it is centred on it; a taller one has its top aligned.
const PANEL_HEIGHT: f64 = 380.0;
/// The card keeps at least this far from the edges of the library.
pub(crate) const EDGE: f64 = 8.0;
/// How long the card takes to open, to close and to change its shape for another page, in
/// milliseconds. All three ease out (fast start, soft landing) and never overshoot.
pub(crate) const OPEN_MS: u32 = 240;
pub(crate) const CLOSE_MS: u32 = 180;
const MORPH_MS: u32 = 220;
/// A wheel click is 1.0; a touchpad reports pixels, this many make one page.
const TOUCHPAD_STEP: f64 = 30.0;
/// How long the engine may take for one page.
const TIMEOUT: Duration = Duration::from_secs(60);

// ---- Where the card goes: pure arithmetic, tested below. ----

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    fn right(self) -> f64 {
        self.x + self.w
    }

    fn bottom(self) -> f64 {
        self.y + self.h
    }

    pub fn centre(self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    fn contains(self, (x, y): (f64, f64)) -> bool {
        x >= self.x && y >= self.y && x <= self.right() && y <= self.bottom()
    }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// What does not change while the card is open: the box the page is fitted into, how wide
/// and tall the panel is and on which side it sits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// The box of the page, centred on the cover.
    pub fit: (f64, f64),
    /// The width of the side panel; 0 when the window is too narrow for one.
    pub panel: f64,
    /// The height of the side panel. It does not depend on the page's shape.
    pub panel_h: f64,
    /// The panel is to the left of the page (there is no room on its right).
    pub panel_left: bool,
}

/// The box, panel size and panel side for a `cover` (in the library's coordinates) in a
/// library `bounds` wide and high. The page grows from the cover's centre in all directions;
/// the panel goes to the right of it, or to the left when the right has no room.
pub fn plan(cover: Rect, bounds: (f64, f64)) -> Plan {
    let room_w = (bounds.0 - 2.0 * EDGE).max(1.0);
    let room_h = (bounds.1 - 2.0 * EDGE).max(1.0);
    let grow = GROWTH.min(room_h / cover.h).min(room_w / cover.w).max(1.0);
    let fit = (cover.w * grow, cover.h * grow);
    let panel = (room_w - GAP - fit.0).clamp(0.0, PANEL_WIDTH);
    let panel = if panel < MIN_PANEL { 0.0 } else { panel };
    let panel_h = PANEL_HEIGHT.min(room_h);
    let (cx, _) = cover.centre();
    let whole = fit.0 + if panel > 0.0 { GAP + panel } else { 0.0 };
    let fits_right = cx - fit.0 / 2.0 + whole <= bounds.0 - EDGE;
    let fits_left = cx + fit.0 / 2.0 - whole >= EDGE;
    let panel_left = match (fits_right, fits_left) {
        (true, _) => false,
        (false, true) => true,
        // Neither: the side with more room is the panel's.
        (false, false) => cx > bounds.0 / 2.0,
    };
    Plan {
        fit,
        panel,
        panel_h,
        panel_left,
    }
}

/// The largest size of `aspect` (width over height) that fits in `fit`.
pub fn fit_aspect(aspect: f64, fit: (f64, f64)) -> (f64, f64) {
    if !(aspect.is_finite() && aspect > 0.0) {
        return fit;
    }
    if aspect > fit.0 / fit.1 {
        (fit.0, fit.0 / aspect)
    } else {
        (fit.1 * aspect, fit.1)
    }
}

/// Where the open card is, for a page picture of the size `thumb`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The page picture.
    pub thumb: Rect,
    /// The panel (its width is 0 when there is none).
    pub panel: Rect,
    /// The whole card: the page and the panel.
    pub card: Rect,
}

/// Places the card: the page picture is centred on the cover; only when that would leave the
/// library is the whole card shifted, just enough to fit.
pub fn place(cover: Rect, bounds: (f64, f64), plan: &Plan, thumb: (f64, f64)) -> Placement {
    let (cx, cy) = cover.centre();
    let (tw, th) = thumb;
    let gap = if plan.panel > 0.0 { GAP } else { 0.0 };
    let card_w = tw + gap + plan.panel;
    let card_h = if plan.panel > 0.0 {
        th.max(plan.panel_h)
    } else {
        th
    };
    let x = if plan.panel_left {
        cx + tw / 2.0 - card_w
    } else {
        cx - tw / 2.0
    };
    let x = x.clamp(EDGE, (bounds.0 - EDGE - card_w).max(EDGE));
    let y = (cy - card_h / 2.0).clamp(EDGE, (bounds.1 - EDGE - card_h).max(EDGE));
    let thumb_x = if plan.panel_left { x + card_w - tw } else { x };
    let panel_x = if plan.panel_left { x } else { x + tw + gap };
    Placement {
        thumb: Rect::new(thumb_x, y + (card_h - th) / 2.0, tw, th),
        panel: Rect::new(panel_x, y, plan.panel, plan.panel_h.min(card_h)),
        card: Rect::new(x, y, card_w, card_h),
    }
}

/// The page picture `t` of the way from the cover to its place (0: on the cover, 1: in its
/// place): position, width and height each move in a straight line, so that with an easing
/// that does not overshoot none of them does either.
pub fn morph_rect(cover: Rect, thumb: Rect, t: f64) -> Rect {
    Rect::new(
        lerp(cover.x, thumb.x, t),
        lerp(cover.y, thumb.y, t),
        lerp(cover.w, thumb.w, t),
        lerp(cover.h, thumb.h, t),
    )
}

/// How far the panel is moved from its place while the card opens: it follows the edge of the
/// page picture that faces it (`now` is the picture's rectangle at that moment, `thumb` where it
/// ends), and its centre follows the picture's centre.
pub fn panel_shift(now: Rect, thumb: Rect, panel_left: bool) -> (f64, f64) {
    let dx = if panel_left {
        now.x - thumb.x
    } else {
        now.right() - thumb.right()
    };
    (dx, now.centre().1 - thumb.centre().1)
}

/// The part of a page that is on show, in the page's own units: 0 to 1 across (`u0`, `u1`) and
/// 0 to 1 down (`v0`, `v1`). The whole page is `Region::FULL`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub u0: f64,
    pub u1: f64,
    pub v0: f64,
    pub v1: f64,
}

impl Region {
    pub const FULL: Region = Region {
        u0: 0.0,
        u1: 1.0,
        v0: 0.0,
        v1: 1.0,
    };

    pub fn lerp(self, to: Region, t: f64) -> Region {
        Region {
            u0: lerp(self.u0, to.u0, t),
            u1: lerp(self.u1, to.u1, t),
            v0: lerp(self.v0, to.v0, t),
            v1: lerp(self.v1, to.v1, t),
        }
    }

    fn width(self) -> f64 {
        self.u1 - self.u0
    }

    fn height(self) -> f64 {
        self.v1 - self.v0
    }
}

/// The region of the page that a cover frame shows. The cover's picture covers `art` (the
/// right half of a wide page, else the whole page) and is as wide over its height as
/// `art_aspect`; the frame shows it filled edge to edge, so a little is cut off where the
/// shapes differ.
pub fn cover_view(art: Region, art_aspect: f64, frame_aspect: f64) -> Region {
    if !(art_aspect.is_finite()
        && art_aspect > 0.0
        && frame_aspect.is_finite()
        && frame_aspect > 0.0)
    {
        return art;
    }
    if frame_aspect < art_aspect {
        // Taller than the picture: the sides are cut off.
        let keep = frame_aspect / art_aspect;
        let cut = art.width() * (1.0 - keep) / 2.0;
        Region {
            u0: art.u0 + cut,
            u1: art.u1 - cut,
            ..art
        }
    } else {
        let keep = art_aspect / frame_aspect;
        let cut = art.height() * (1.0 - keep) / 2.0;
        Region {
            v0: art.v0 + cut,
            v1: art.v1 - cut,
            ..art
        }
    }
}

/// What of its picture each of the card's two pictures shows at the start of the opening (on
/// the cover) and at its end (in place).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Views {
    /// The cover's own picture, shown until the page arrives.
    pub art: (Region, Region),
    /// The page the card shows, once it has arrived.
    pub page: (Region, Region),
}

/// The views of the opening. The cover's picture is `art_aspect` wide over high and the cover
/// shows its part `shown` (`shown_aspect`) in a frame `cover_aspect`; the card ends at the
/// shape of the page it shows, `target_aspect`. When that is the cover's own page, the cover
/// unfolds to the whole page. When it is another page, the cover's picture keeps what the
/// cover showed, cut to the final shape (never stretched), and the page comes as if it had
/// been the cover.
pub fn opening_views(
    shown: Region,
    shown_aspect: f64,
    art_aspect: f64,
    target_aspect: f64,
    cover_aspect: f64,
) -> Views {
    let start = cover_view(shown, shown_aspect, cover_aspect);
    if (art_aspect / target_aspect - 1.0).abs() < 0.01 || !target_aspect.is_finite() {
        return Views {
            art: (start, Region::FULL),
            page: (start, Region::FULL),
        };
    }
    Views {
        art: (start, cover_view(shown, shown_aspect, target_aspect)),
        page: (
            cover_view(Region::FULL, target_aspect, cover_aspect),
            Region::FULL,
        ),
    }
}

/// How a page picture of the size `size` is moved and scaled so that the region `view` of it
/// fills the picture's place: the translation, then the scale.
pub fn stage_transform(view: Region, size: (f64, f64)) -> ((f64, f64), (f64, f64)) {
    let (sx, sy) = (1.0 / view.width().max(1e-6), 1.0 / view.height().max(1e-6));
    ((-view.u0 * size.0 * sx, -view.v0 * size.1 * sy), (sx, sy))
}

/// How opaque the panel is `t` into the opening: it fades in as it slides out.
pub fn panel_opacity(t: f64) -> f64 {
    (t / 0.8).clamp(0.0, 1.0)
}

/// How strong the card's shadow is: none on the cover, full in place.
pub fn shadow_opacity(t: f64) -> f64 {
    t.clamp(0.0, 1.0)
}

// ---- What the panel shows. ----

/// One line of the panel.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub label: &'static str,
    pub value: String,
    /// Shown small and dim (the folder).
    pub dim: bool,
}

/// The heading: the document's own title, or else its name in the library.
pub fn heading(properties: &Properties, name: &str) -> String {
    properties
        .title
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.to_string())
}

/// The lines under the heading, the only place that decides which properties are shown and
/// in which order: those the file has, then the page count and the folder.
pub fn rows(properties: &Properties, folder: &str) -> Vec<Row> {
    let mut out = Vec::new();
    let mut add = |label, value: &Option<String>| {
        if let Some(value) = value.as_ref().filter(|v| !v.is_empty()) {
            out.push(Row {
                label,
                value: value.clone(),
                dim: false,
            });
        }
    };
    add("Author", &properties.author);
    add("Subject", &props::clean(&properties.subject));
    add("Keywords", &properties.keywords);
    add("Published", &properties.date.map(props::show_date));
    if properties.pages > 0 {
        out.push(Row {
            label: "Pages",
            value: properties.pages.to_string(),
            dim: false,
        });
    }
    out.push(Row {
        label: "Folder",
        value: folder.to_string(),
        dim: true,
    });
    out
}

/// A small button that copies `text` (the folder's path) and shows a tick for a moment.
fn copy_button(text: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy Folder Path")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Copy Folder Path")]);
    let text = text.to_string();
    button.connect_clicked(move |button| {
        button.clipboard().set_text(&text);
        button.set_icon_name("object-select-symbolic");
        button.set_tooltip_text(Some("Copied"));
        let button = button.downgrade();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            if let Some(button) = button.upgrade() {
                button.set_icon_name("edit-copy-symbolic");
                button.set_tooltip_text(Some("Copy Folder Path"));
            }
        });
    });
    button
}

/// "Page 5 of 162".
pub fn page_text(page: usize, pages: usize) -> String {
    format!("Page {} of {pages}", page + 1)
}

/// The page after `steps` wheel steps from `page` (counted from 0), kept inside the document.
pub fn turn(page: usize, steps: i64, pages: usize) -> usize {
    (page as i64 + steps).clamp(0, pages.saturating_sub(1) as i64) as usize
}

/// How many pages a wheel moved, `acc` carrying what is left over to the next event.
pub fn wheel_steps(acc: &mut f64, delta: f64, step: f64) -> i64 {
    *acc += delta;
    let steps = (*acc / step).trunc();
    *acc -= steps * step;
    steps as i64
}

// ---- Drawing pages on a background thread. ----

pub(crate) struct Job {
    pub serial: u64,
    pub path: PathBuf,
    pub page: usize,
    /// The room the page has, in pixels; it is drawn as large as fits.
    pub room: (u32, u32),
    /// The password the document opens with, if it has one.
    pub password: Option<String>,
    /// The file changed: it is read again even if it is the document open already.
    pub reload: bool,
    /// The card was just opened for this document: its properties are sent again even if
    /// the worker has the document open from last time.
    pub announce: bool,
}

pub(crate) enum Reply {
    Opened(PathBuf, Properties),
    /// The document needs a password that was not given or is wrong.
    Locked(PathBuf),
    Page {
        serial: u64,
        result: Result<RenderedPage, String>,
    },
}

/// Why the worker could not open a document.
enum Opening {
    Read(String),
    Engine(OpenError),
}

impl std::fmt::Display for Opening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Opening::Read(e) => f.write_str(e),
            Opening::Engine(e) => write!(f, "{e}"),
        }
    }
}

/// The worker: keeps the document of the latest job open; of several waiting jobs only the
/// newest is drawn, and a job is given up on when a newer one arrives.
pub(crate) fn worker(jobs: mpsc::Receiver<Job>, replies: mpsc::Sender<Reply>) {
    let mut session = Session::new();
    let mut open: Option<(PathBuf, _)> = None;
    let mut next: Option<Job> = None;
    loop {
        let Some(mut job) = next.take().or_else(|| jobs.recv().ok()) else {
            return;
        };
        while let Ok(newer) = jobs.try_recv() {
            // What the skipped job asked for is still wanted.
            let (reload, announce) = (job.reload || newer.reload, job.announce || newer.announce);
            job = newer;
            job.reload = reload;
            job.announce = announce;
        }
        let mut announce = false;
        if job.reload
            && let Some((_, id)) = open.take()
        {
            session.close(id);
        }
        if open.as_ref().is_none_or(|(p, _)| *p != job.path) {
            if let Some((_, id)) = open.take() {
                session.close(id);
            }
            let name = job.path.display().to_string();
            let opened = std::fs::read(&job.path)
                .map_err(|e| Opening::Read(e.to_string()))
                .and_then(|bytes| {
                    session
                        .open(&name, None, Arc::new(bytes), job.password.as_deref())
                        .map_err(Opening::Engine)
                });
            match opened {
                Ok(id) => {
                    open = Some((job.path.clone(), id));
                    announce = true;
                }
                Err(Opening::Engine(OpenError::NeedsPassword | OpenError::WrongPassword)) => {
                    let _ = replies.send(Reply::Locked(job.path.clone()));
                    // The page that was asked for will never come.
                    let _ = replies.send(Reply::Page {
                        serial: job.serial,
                        result: Err("locked".to_string()),
                    });
                    continue;
                }
                Err(e) => {
                    let _ = replies.send(Reply::Page {
                        serial: job.serial,
                        result: Err(e.to_string()),
                    });
                    continue;
                }
            }
        }
        let Some((_, id)) = &open else { continue };
        if (announce || job.announce)
            && let Some(properties) = props::read(&session, *id)
        {
            let _ = replies.send(Reply::Opened(job.path.clone(), properties));
        }
        let Some(doc) = session.get(*id) else {
            continue;
        };
        let Some(page) = doc
            .info
            .pages
            .get(job.page.min(doc.info.pages.len().saturating_sub(1)))
        else {
            continue;
        };
        let scale =
            (job.room.0 as f32 / page.width.max(1.0)).min(job.room.1 as f32 / page.height.max(1.0));
        doc.renderer.set_queue(vec![RenderRequest {
            page: job.page.min(doc.info.pages.len().saturating_sub(1)),
            scale,
            tag: job.serial,
            ..Default::default()
        }]);
        let started = std::time::Instant::now();
        let result = loop {
            if let Ok(newer) = jobs.try_recv() {
                next = Some(newer);
                break None;
            }
            if let Some(result) = doc.renderer.try_recv()
                && result.request.tag == job.serial
            {
                break Some(result);
            }
            if started.elapsed() > TIMEOUT {
                break Some(RenderedPage {
                    error: Some("the page took too long".to_string()),
                    ..empty_page()
                });
            }
            std::thread::sleep(Duration::from_millis(4));
        };
        if let Some(result) = result {
            let result = match result.error {
                Some(e) => Err(e),
                None => Ok(result),
            };
            if replies
                .send(Reply::Page {
                    serial: job.serial,
                    result,
                })
                .is_err()
            {
                return;
            }
        }
    }
}

fn empty_page() -> RenderedPage {
    RenderedPage {
        request: RenderRequest::default(),
        width: 0,
        height: 0,
        rgba: Default::default(),
        error: None,
        text: None,
        warnings: Vec::new(),
        millis: 0,
    }
}

/// The picture of a drawn page, ready to show. Must run on the main thread.
pub(crate) fn texture(page: &RenderedPage) -> gdk::MemoryTexture {
    let bytes = glib::Bytes::from(page.rgba.as_ref());
    gdk::MemoryTexture::new(
        page.width as i32,
        page.height as i32,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &bytes,
        page.width as usize * 4,
    )
}

// ---- The card on the screen. ----

#[derive(Default)]
struct State {
    open: bool,
    path: PathBuf,
    name: String,
    folder: String,
    properties: Properties,
    /// The page shown, or on its way, counted from 0.
    page: usize,
    /// The newest request; older answers are ignored.
    serial: u64,
    waiting: bool,
    /// Counts openings and closings, so that a closing that was overtaken does nothing.
    generation: u64,
    cover: Option<Rect>,
    plan: Option<Plan>,
    room: (u32, u32),
    wheel: f64,
    /// How far the opening has come, 0 (on the cover) to 1 (in place).
    t: f64,
    /// What part of the page each picture shows, on the cover and in place.
    views: Option<Views>,
    /// The page picture changes its size from `size_from` to `size_to`; `morph` is how far
    /// it has come, 0 to 1.
    size_from: (f64, f64),
    size_to: (f64, f64),
    morph: f64,
    /// How large the library is.
    bounds: (f64, f64),
    /// The document needs a password that is not known yet.
    locked: bool,
    /// The cover is a picture from a file and is what the page area shows, until the wheel
    /// turns a page.
    showing_image: bool,
    /// The next request makes the worker read the file again.
    reload: bool,
    /// The next request asks the worker to send the properties (a card was just opened).
    announce: bool,
    /// Where the card was put and how its widgets are sized (to change them only when they
    /// changed).
    placed: Option<Placement>,
    layout: [i32; 8],
}

/// Called when the properties of the document at the path were saved; the second argument
/// is the title it has now.
pub type Changed = dyn Fn(&Path, Option<String>);

/// What a clicked card gives the reader: the page picture it shows and where that is, in the
/// coordinates of the window (`gtk::Root`) the card is in.
pub struct Launch {
    pub paintable: gdk::Paintable,
    pub from: Rect,
}

/// Opens a document in the reader at a page, flying the card's page into it.
type Open = dyn Fn(&Path, usize, Launch);

/// What the card asks of the library around it.
pub struct Hooks {
    /// A short notice at the bottom of the library.
    pub toast: Box<dyn Fn(&str)>,
    /// Whether the reader has this document open (so that it must not be changed under it).
    pub busy: Box<dyn Fn(&Path) -> bool>,
    /// The properties of a document were saved; its title now is the second argument.
    pub changed: Box<Changed>,
    /// The "Unlock" button: ask for the document's password.
    pub unlock: Box<dyn Fn(&Path)>,
}

/// The picture the card starts from: the whole page as the cover has drawn it (small), which
/// stays on show until the sharp page arrives.
pub struct Art {
    pub paintable: gdk::Paintable,
    /// The size in points of the page (`None` for a picture from a file, which is its own
    /// page). A page wider than it is tall is shown on the cover by its right half only.
    pub page_size: Option<(f64, f64)>,
    /// The size in points of every page of the document (empty while not known).
    pub page_sizes: Vec<(f64, f64)>,
}

/// The right half of a page: what a cover shows of a wide page.
const FRONT: Region = Region {
    u0: 0.5,
    u1: 1.0,
    v0: 0.0,
    v1: 1.0,
};

pub struct Preview {
    /// Holds the card's parts so that they can be moved and scaled without laying them out
    /// again.
    holder: gtk::Fixed,
    thumb_shadow: gtk::Box,
    thumb_frame: gtk::Box,
    panel_shadow: gtk::Box,
    panel_frame: gtk::Box,
    thumb: gtk::Overlay,
    /// The page pictures lie in here, each moved and scaled to show the region that is on show.
    stage: gtk::Fixed,
    /// The cover's own picture (shown until the sharp page arrives) and the sharp page.
    art_picture: gtk::Picture,
    page_picture: gtk::Picture,
    page_label: gtk::Label,
    /// Shown on the page area while the document is locked.
    lock_icon: gtk::Image,
    /// The pencil.
    edit: gtk::Button,
    /// The panel shows either the read-only view ("read") or the editor ("edit").
    panel_stack: gtk::Stack,
    edit_page: gtk::Box,
    heading: gtk::Label,
    list: gtk::Box,
    editor: RefCell<Option<Rc<propedit::Form>>>,
    state: RefCell<State>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    morphing: RefCell<Option<adw::TimedAnimation>>,
    jobs: mpsc::Sender<Job>,
    replies: mpsc::Receiver<Reply>,
    polling: Cell<bool>,
    on_open: Box<Open>,
    settings: Rc<RefCell<Settings>>,
    passwords: Passwords,
    hooks: RefCell<Option<Rc<Hooks>>>,
    /// The cover in the grid that the open card came from.
    source: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    /// The whole tile in the grid around that cover (its background, title and page), which
    /// fades out as the card opens: the card shows all of it itself.
    tile: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    /// Documents saved since the worker read them.
    stale: RefCell<Vec<PathBuf>>,
    me: Weak<Preview>,
}

fn picture() -> gtk::Picture {
    gtk::Picture::builder()
        .can_shrink(true)
        .content_fit(gtk::ContentFit::Fill)
        .can_target(false)
        .build()
}

/// A widget that only draws a shadow.
fn shadow() -> gtk::Box {
    gtk::Box::builder()
        .css_classes(["hover-shadow"])
        .can_target(false)
        .build()
}

impl Preview {
    /// `on_open` is called with the document when its page is clicked, the page to open it
    /// at (the page it shows) and the
    /// picture to fly into the reader. The pencil turns the
    /// panel into the property editor; what is saved goes to the PDF, to `settings` (tags,
    /// cover, collections) and, for protected documents, uses `passwords`. `set_hooks`
    /// connects the rest.
    pub fn new(
        on_open: impl Fn(&Path, usize, Launch) + 'static,
        settings: Rc<RefCell<Settings>>,
        passwords: Passwords,
    ) -> Rc<Preview> {
        let (jobs, job_queue) = mpsc::channel();
        let (done, replies) = mpsc::channel();
        std::thread::spawn(move || worker(job_queue, done));

        let art_picture = picture();
        let page_picture = picture();
        page_picture.set_visible(false);
        let stage = gtk::Fixed::new();
        stage.put(&art_picture, 0.0, 0.0);
        stage.put(&page_picture, 0.0, 0.0);
        let page_label = gtk::Label::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(8)
            .can_target(false)
            .css_classes(["osd", "caption", "numeric", "page-pill"])
            .build();
        // A picture of any size must not make the page area larger than the card says: the
        // clip gives the picture the room there is, whatever its own size is.
        let clip = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .kinetic_scrolling(false)
            .child(&stage)
            .build();
        let thumb = gtk::Overlay::builder()
            .child(&clip)
            .overflow(gtk::Overflow::Hidden)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["card"])
            .cursor(&gdk::Cursor::from_name("pointer", None).unwrap_or_else(|| {
                gdk::Cursor::from_name("default", None).expect("the default cursor exists")
            }))
            .build();
        thumb.add_overlay(&page_label);
        let thumb_frame = gtk::Box::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .css_classes(["hover-card"])
            .build();
        thumb_frame.append(&thumb);
        let lock_icon = gtk::Image::builder()
            .icon_name("system-lock-screen-symbolic")
            .pixel_size(64)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .visible(false)
            .build();
        thumb.add_overlay(&lock_icon);

        // The panel's read-only view: the heading and the pencil, and the lines below.
        let heading = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(3)
            .max_width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["title-2"])
            .build();
        let edit = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Edit Properties")
            .valign(gtk::Align::Start)
            .css_classes(["flat", "circular"])
            .build();
        edit.update_property(&[gtk::accessible::Property::Label("Edit Properties")]);
        let top = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(8)
            .margin_start(14)
            .margin_end(14)
            .build();
        top.append(&heading);
        top.append(&edit);
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_bottom(12)
            .margin_start(14)
            .margin_end(14)
            .build();
        let list_scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(false)
            .propagate_natural_width(false)
            .overlay_scrolling(true)
            .vexpand(true)
            .build();
        let read_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        read_page.append(&top);
        read_page.append(&list_scroll);
        let edit_page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        let panel_stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
        panel_stack.add_named(&read_page, Some("read"));
        panel_stack.add_named(&edit_page, Some("edit"));
        // The panel is clipped to its size, whatever it holds.
        let panel = gtk::Box::builder()
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card"])
            .hexpand(true)
            .vexpand(true)
            .build();
        panel.append(&panel_stack);
        let panel_frame = gtk::Box::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .css_classes(["hover-card"])
            .build();
        panel_frame.append(&panel);

        let thumb_shadow = shadow();
        let panel_shadow = shadow();
        let holder = gtk::Fixed::builder()
            .overflow(gtk::Overflow::Visible)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        for part in [&thumb_shadow, &thumb_frame, &panel_shadow, &panel_frame] {
            holder.put(part, 0.0, 0.0);
        }

        let preview = Rc::new_cyclic(|me| Preview {
            holder,
            thumb_shadow,
            thumb_frame,
            panel_shadow,
            panel_frame,
            thumb,
            stage,
            art_picture,
            page_picture,
            page_label,
            lock_icon,
            edit: edit.clone(),
            panel_stack,
            edit_page,
            heading,
            list,
            editor: RefCell::new(None),
            state: RefCell::default(),
            animation: RefCell::new(None),
            morphing: RefCell::new(None),
            jobs,
            replies,
            polling: Cell::new(false),
            on_open: Box::new(on_open),
            settings,
            passwords,
            hooks: RefCell::new(None),
            source: RefCell::new(None),
            tile: RefCell::new(None),
            stale: RefCell::new(Vec::new()),
            me: me.clone(),
        });

        let me = preview.me.clone();
        edit.connect_clicked(move |_| {
            if let Some(preview) = me.upgrade() {
                preview.begin_edit();
            }
        });
        // A click on the page opens the document (not while the properties are edited, so
        // that nothing typed is lost): the page flies into the reader.
        let click = gtk::GestureClick::new();
        let me = preview.me.clone();
        click.connect_released(move |_, _, _, _| {
            if let Some(preview) = me.upgrade() {
                if preview.editor.borrow().is_some() {
                    return;
                }
                preview.launch();
            }
        });
        preview.thumb.add_controller(click);
        // The wheel over the page turns its pages.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = preview.me.clone();
        scroll.connect_scroll(move |controller, _, dy| {
            if let Some(preview) = me.upgrade() {
                preview.wheel(dy, controller.unit() == gdk::ScrollUnit::Wheel);
            }
            glib::Propagation::Stop
        });
        preview.thumb.add_controller(scroll);
        // Escape leaves the editor (and asks first when something would be lost).
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = preview.me.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(preview) = me.upgrade()
            {
                // Taken out first: the editor may end itself, which changes the slot.
                let editor = preview.editor.borrow().clone();
                if let Some(editor) = editor {
                    editor.escape();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        preview.holder.add_controller(keys);
        preview
    }

    /// The card, to be put in an overlay above the grid.
    pub fn widget(&self) -> &gtk::Widget {
        self.holder.upcast_ref()
    }

    /// Whether the card is on the screen, opening or open.
    pub fn is_open(&self) -> bool {
        self.state.borrow().open
    }

    /// Opens the card for the document at `path` (`name` is what the library calls it) on a
    /// cover at `cover`, in the coordinates of the overlay that holds `widget()`, which is
    /// `bounds` large. `art` is the cover's picture, shown until the page itself is drawn;
    /// `source` is the cover in the grid, which is hidden while the card is on it, and the
    /// tile around it, which fades out while the card opens.
    pub fn show(
        &self,
        path: &Path,
        name: &str,
        cover: Rect,
        bounds: (f64, f64),
        art: Option<Art>,
        (source, tile): (&gtk::Widget, &gtk::Widget),
    ) {
        self.stop_animations();
        self.drop_editor();
        self.reveal_source();
        let plan = plan(cover, bounds);
        let scale = f64::from(self.thumb.scale_factor().max(1));
        let room = (
            (plan.fit.0 * scale).round() as u32,
            (plan.fit.1 * scale).round() as u32,
        );
        let folder = path
            .parent()
            .map_or_else(String::new, |p| p.display().to_string());
        // The page the document was left on; a document never opened shows its cover.
        let (page, showing_image) = {
            let settings = self.settings.borrow();
            match (settings.left_on(path), settings.cover(path)) {
                (Some(n), _) => (n, false),
                (None, CoverChoice::Page(n)) => (n, false),
                (None, CoverChoice::Image(_)) => (0, true),
                (None, CoverChoice::First) => (0, false),
            }
        };
        let reload = {
            let mut stale = self.stale.borrow_mut();
            let had = stale.iter().any(|p| p == path);
            stale.retain(|p| p != path);
            had
        };
        // What the cover shows, and so what the page picture starts as; and the shape of the
        // page the card shows, so that the picture's final size is known before it moves.
        let cover_aspect = cover.w / cover.h.max(1.0);
        let finite = |a: f64| a.is_finite() && a > 0.0;
        let (art_aspect, shown, shown_aspect) = match &art {
            Some(art) => {
                let drawn = f64::from(art.paintable.intrinsic_width())
                    / f64::from(art.paintable.intrinsic_height().max(1));
                let drawn = if finite(drawn) { drawn } else { cover_aspect };
                match art.page_size {
                    Some((w, h)) if !showing_image && finite(w / h.max(1.0)) => {
                        let aspect = w / h;
                        // The cover shows the right half of a wide page, else the whole page.
                        if w > h {
                            (aspect, FRONT, aspect / 2.0)
                        } else {
                            (aspect, Region::FULL, aspect)
                        }
                    }
                    _ => (drawn, Region::FULL, drawn),
                }
            }
            None => (cover_aspect, Region::FULL, cover_aspect),
        };
        // A picture chosen as the cover is shown as it is; else the page the card shows.
        let target_aspect = art
            .as_ref()
            .filter(|_| !showing_image)
            .and_then(|art| {
                let last = art.page_sizes.len().checked_sub(1)?;
                let (w, h) = art.page_sizes[page.min(last)];
                Some(w / h.max(1.0)).filter(|&a| finite(a))
            })
            .unwrap_or(art_aspect);
        let views = opening_views(shown, shown_aspect, art_aspect, target_aspect, cover_aspect);
        let size = fit_aspect(target_aspect, plan.fit);
        {
            let mut s = self.state.borrow_mut();
            s.generation += 1;
            *s = State {
                open: true,
                page,
                showing_image,
                announce: true,
                reload,
                bounds,
                path: path.to_path_buf(),
                name: name.to_string(),
                folder,
                generation: s.generation,
                serial: s.serial,
                cover: Some(cover),
                plan: Some(plan),
                room,
                views: Some(views),
                size_from: size,
                size_to: size,
                morph: 1.0,
                ..State::default()
            };
        }
        *self.source.borrow_mut() = Some(source.downgrade());
        *self.tile.borrow_mut() = Some(tile.downgrade());
        self.art_picture
            .set_paintable(art.as_ref().map(|a| &a.paintable));
        self.art_picture.set_visible(art.is_some());
        self.page_picture.set_paintable(gdk::Paintable::NONE);
        self.page_picture.set_visible(false);
        self.page_label.set_visible(false);
        self.panel_stack.set_visible_child_name("read");
        self.refresh_panel();
        self.panel_frame.set_visible(plan.panel > 0.0);
        self.panel_shadow.set_visible(plan.panel > 0.0);
        self.state.borrow_mut().layout = [i32::MIN; 8];
        self.apply();
        self.holder.set_can_target(true);
        self.holder.set_visible(true);
        self.request();
        self.run_open(0.0, 1.0, OPEN_MS);
        self.watch_pointer();
    }

    /// Closes the card once the pointer is no longer on it. GTK sends the pointer's crossing
    /// events to the cover below until the pointer moves, so the card cannot rely on its own.
    fn watch_pointer(&self) {
        let generation = self.state.borrow().generation;
        let me = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(60), move || {
            let Some(preview) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            {
                let s = preview.state.borrow();
                if !s.open || s.generation != generation {
                    return glib::ControlFlow::Break;
                }
            }
            // While the properties are edited the card stays, wherever the pointer is.
            if preview.editor.borrow().is_none() && !preview.pointer_on_card() {
                preview.hide();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// Where the pointer is, in the coordinates of the overlay that holds the card: `None`
    /// if that cannot be told, `Some(None)` if it is outside the window.
    fn pointer_place(&self) -> Option<Option<(f64, f64)>> {
        let native = self.holder.native()?;
        let pointer = native.display().default_seat()?.pointer()?;
        let surface = native.surface()?;
        let (at, x, y) = pointer.surface_at_position();
        if at.as_ref() != Some(&surface) {
            return Some(None);
        }
        let overlay = self.holder.parent()?;
        let (dx, dy) = native.surface_transform();
        let point = gtk::graphene::Point::new((x - dx) as f32, (y - dy) as f32);
        let p = native.compute_point(&overlay, &point)?;
        Some(Some((f64::from(p.x()), f64::from(p.y()))))
    }

    /// Where the pointer is over the library, if that can be told.
    fn pointer_at(&self) -> Option<(f64, f64)> {
        self.pointer_place().flatten()
    }

    /// Whether the pointer is over the page, the panel or the cover the card came from.
    fn pointer_on_card(&self) -> bool {
        let at = match self.pointer_place() {
            None => return true,
            Some(None) => return false,
            Some(Some(at)) => at,
        };
        let s = self.state.borrow();
        s.cover.is_some_and(|c| c.contains(at))
            || s.placed
                .is_some_and(|p| p.thumb.contains(at) || (p.panel.w > 0.0 && p.panel.contains(at)))
    }

    /// Closes the card, folding it back into its cover. Not while the properties are edited.
    pub fn hide(&self) {
        if self.editor.borrow().is_some() {
            return;
        }
        let from = {
            let mut s = self.state.borrow_mut();
            if !s.open {
                return;
            }
            s.open = false;
            s.generation += 1;
            s.t
        };
        self.holder.set_can_target(false);
        let generation = self.state.borrow().generation;
        self.run_open(from, 0.0, CLOSE_MS);
        if let Some(animation) = &*self.animation.borrow() {
            let me = self.me.clone();
            animation.connect_done(move |_| {
                if let Some(preview) = me.upgrade()
                    && preview.state.borrow().generation == generation
                {
                    // The card is exactly on the cover again: the cover takes its place.
                    preview.holder.set_visible(false);
                    preview.reveal_source();
                }
            });
        }
    }

    /// A click that GTK gave to a cover under the card (the pointer has not moved since the
    /// card opened): while the card is open it is the card's, so it opens the document if it
    /// is on the page (or the card's own cover) and does nothing on the panel. Says whether
    /// the card took it.
    pub fn click_through(&self) -> bool {
        if !self.state.borrow().open {
            return false;
        }
        let on_page = self.pointer_at().is_some_and(|at| {
            let s = self.state.borrow();
            s.cover.is_some_and(|c| c.contains(at))
                || s.placed.is_some_and(|p| p.thumb.contains(at))
        });
        if on_page && self.editor.borrow().is_none() {
            self.launch();
        }
        true
    }

    /// The card was clicked: the document opens, and the page picture the card shows flies
    /// from the card into the reader.
    fn launch(&self) {
        let (path, page) = {
            let s = self.state.borrow();
            if !s.open {
                return;
            }
            (s.path.clone(), s.page)
        };
        let shown = [&self.page_picture, &self.art_picture]
            .into_iter()
            .find(|p| p.is_visible())
            .and_then(|p| p.paintable());
        let from = self
            .holder
            .root()
            .and_then(|root| self.thumb_frame.compute_bounds(&root));
        // The reader takes the card's place, then the card goes (in the same frame).
        if let (Some(paintable), Some(b)) = (shown, from) {
            let from = Rect::new(
                f64::from(b.x()),
                f64::from(b.y()),
                f64::from(b.width()),
                f64::from(b.height()),
            );
            (self.on_open)(&path, page, Launch { paintable, from });
        }
        self.hide_now();
    }

    /// Closes the card at once, without animation (and drops what is being edited).
    pub fn hide_now(&self) {
        {
            let mut s = self.state.borrow_mut();
            s.open = false;
            s.generation += 1;
        }
        self.stop_animations();
        self.drop_editor();
        self.reveal_source();
        self.holder.set_can_target(false);
        self.holder.set_visible(false);
    }

    fn stop_animations(&self) {
        for slot in [&self.animation, &self.morphing] {
            if let Some(animation) = slot.borrow_mut().take() {
                animation.pause();
            }
        }
    }

    /// Shows the original cover in the grid again.
    fn reveal_source(&self) {
        if let Some(source) = self.source.borrow().as_ref().and_then(|w| w.upgrade()) {
            source.set_opacity(1.0);
        }
        if let Some(tile) = self.tile.borrow().as_ref().and_then(|w| w.upgrade()) {
            tile.set_opacity(1.0);
        }
    }

    /// Runs the opening (or, going back to 0, the closing): the page picture goes from its
    /// cover to its place in one motion. The easing only slows down, it never overshoots.
    fn run_open(&self, from: f64, to: f64, millis: u32) {
        if let Some(old) = self.animation.borrow_mut().take() {
            old.pause();
        }
        let me = self.me.clone();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(preview) = me.upgrade() {
                preview.state.borrow_mut().t = value;
                preview.apply();
            }
        });
        let animation = adw::TimedAnimation::new(&self.holder, from, to, millis, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        *self.animation.borrow_mut() = Some(animation.clone());
        animation.play();
    }

    /// The page picture changes smoothly to `target` (another page has another shape).
    fn morph_to(&self, target: (f64, f64), millis: u32) {
        if let Some(old) = self.morphing.borrow_mut().take() {
            old.pause();
        }
        {
            let mut s = self.state.borrow_mut();
            let now = (
                lerp(s.size_from.0, s.size_to.0, s.morph),
                lerp(s.size_from.1, s.size_to.1, s.morph),
            );
            s.size_from = now;
            s.size_to = target;
            s.morph = 0.0;
            if (now.0 - target.0).abs() < 1.0 && (now.1 - target.1).abs() < 1.0 {
                s.size_from = target;
                s.morph = 1.0;
                return;
            }
        }
        let me = self.me.clone();
        let step = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(preview) = me.upgrade() {
                preview.state.borrow_mut().morph = value;
                preview.apply();
            }
        });
        let animation = adw::TimedAnimation::new(&self.holder, 0.0, 1.0, millis, step);
        animation.set_easing(adw::Easing::EaseOutCubic);
        *self.morphing.borrow_mut() = Some(animation.clone());
        animation.play();
    }

    /// Puts the card where `t` and the picture's size say. Only transforms and opacities
    /// change on most frames; the widgets are sized again only when a size changed.
    fn apply(&self) {
        let (cover, plan, bounds, t, size, views) = {
            let s = self.state.borrow();
            let (Some(cover), Some(plan)) = (s.cover, s.plan) else {
                return;
            };
            let size = (
                lerp(s.size_from.0, s.size_to.0, s.morph).round().max(1.0),
                lerp(s.size_from.1, s.size_to.1, s.morph).round().max(1.0),
            );
            (
                cover,
                plan,
                s.bounds,
                s.t,
                size,
                s.views.unwrap_or(Views {
                    art: (Region::FULL, Region::FULL),
                    page: (Region::FULL, Region::FULL),
                }),
            )
        };
        let mut placed = place(cover, bounds, &plan, size);
        placed.thumb.x = placed.thumb.x.round();
        placed.thumb.y = placed.thumb.y.round();
        placed.panel.x = placed.panel.x.round();
        placed.panel.y = placed.panel.y.round();
        placed.panel.h = placed.panel.h.round();
        let origin = (placed.card.x.round(), placed.card.y.round());
        let layout = [
            origin.0 as i32,
            origin.1 as i32,
            placed.card.w.ceil() as i32,
            placed.card.h.ceil() as i32,
            size.0 as i32,
            size.1 as i32,
            placed.panel.w.round() as i32,
            placed.panel.h as i32,
        ];
        let changed = {
            let mut s = self.state.borrow_mut();
            s.placed = Some(placed);
            std::mem::replace(&mut s.layout, layout) != layout
        };
        if changed {
            self.holder.set_margin_start(layout[0]);
            self.holder.set_margin_top(layout[1]);
            self.holder.set_size_request(layout[2], layout[3]);
            for part in [&self.thumb_frame, &self.thumb_shadow] {
                part.set_size_request(layout[4], layout[5]);
            }
            for part in [&self.panel_frame, &self.panel_shadow] {
                part.set_size_request(layout[6], layout[7]);
            }
            for picture in [&self.page_picture, &self.art_picture] {
                picture.set_size_request(layout[4], layout[5]);
            }
        }
        // The page picture's rectangle now, between the cover and its place.
        let now = morph_rect(cover, placed.thumb, t);
        let point = |x: f64, y: f64| gtk::graphene::Point::new(x as f32, y as f32);
        let thumb_transform = gtk::gsk::Transform::new()
            .translate(&point(now.x - origin.0, now.y - origin.1))
            .scale((now.w / size.0) as f32, (now.h / size.1) as f32);
        for part in [&self.thumb_frame, &self.thumb_shadow] {
            self.holder
                .set_child_transform(part, Some(&thumb_transform));
        }
        // The panel follows the picture's edge and fades in.
        let (dx, dy) = panel_shift(now, placed.thumb, plan.panel_left);
        let panel_transform = gtk::gsk::Transform::new().translate(&point(
            placed.panel.x - origin.0 + dx,
            placed.panel.y - origin.1 + dy,
        ));
        for part in [&self.panel_frame, &self.panel_shadow] {
            self.holder
                .set_child_transform(part, Some(&panel_transform));
        }
        // What of the page is on show: the cover's part at first, the whole page in the end.
        for (picture, (from, to)) in [
            (&self.page_picture, views.page),
            (&self.art_picture, views.art),
        ] {
            let ((tx, ty), (sx, sy)) = stage_transform(from.lerp(to, t), size);
            let transform = gtk::gsk::Transform::new()
                .translate(&point(tx, ty))
                .scale(sx as f32, sy as f32);
            self.stage.set_child_transform(picture, Some(&transform));
        }
        self.thumb_shadow.set_opacity(shadow_opacity(t));
        self.panel_shadow
            .set_opacity(shadow_opacity(t) * panel_opacity(t));
        self.panel_frame.set_opacity(panel_opacity(t));
        self.page_label.set_opacity(panel_opacity(t));
        // The card is exactly on the cover at first and takes its place.
        if let Some(source) = self.source.borrow().as_ref().and_then(|w| w.upgrade()) {
            source.set_opacity(0.0);
        }
        // The tile around the cover fades out as the card's panel fades in.
        if let Some(tile) = self.tile.borrow().as_ref().and_then(|w| w.upgrade()) {
            tile.set_opacity(1.0 - panel_opacity(t));
        }
    }

    /// Fills the panel from what is known now.
    fn refresh_panel(&self) {
        let s = self.state.borrow();
        self.lock_icon.set_visible(s.locked);
        // A locked document is edited after it is unlocked.
        self.edit.set_visible(!s.locked);
        self.heading.set_label(&heading(&s.properties, &s.name));
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut lines = if s.locked {
            Vec::new()
        } else {
            rows(&s.properties, &s.folder)
        };
        if s.locked {
            lines.push(Row {
                label: "Password",
                value: "This document asks for a password before it can be shown.".to_string(),
                dim: false,
            });
            lines.push(Row {
                label: "Folder",
                value: s.folder.clone(),
                dim: true,
            });
        } else {
            // The tags come from the settings, not from the file; they go before the page
            // count and the folder.
            let (tags, collections) = {
                let settings = self.settings.borrow();
                (settings.tags(&s.path), settings.collections_of(&s.path))
            };
            for (label, list) in [("Tags", tags), ("Collections", collections)] {
                if list.is_empty() {
                    continue;
                }
                let at = lines
                    .iter()
                    .position(|r| r.label == "Pages" || r.label == "Folder")
                    .unwrap_or(lines.len());
                lines.insert(
                    at,
                    Row {
                        label,
                        value: list.join(", "),
                        dim: false,
                    },
                );
            }
        }
        for row in lines {
            let line = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .build();
            let label = gtk::Label::builder()
                .label(row.label)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();
            let value = gtk::Label::builder()
                .label(&row.value)
                .xalign(0.0)
                .max_width_chars(1)
                .hexpand(true)
                .build();
            if row.dim {
                value.add_css_class("caption");
                value.add_css_class("dim-label");
                value.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                value.set_tooltip_text(Some(&row.value));
            } else {
                value.set_wrap(true);
                value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                value.set_lines(3);
                value.set_ellipsize(gtk::pango::EllipsizeMode::End);
            }
            line.append(&label);
            if row.label == "Folder" {
                // The folder's path with a button that copies it.
                let with_copy = gtk::Box::builder().spacing(6).build();
                with_copy.append(&value);
                with_copy.append(&copy_button(&row.value));
                line.append(&with_copy);
            } else {
                line.append(&value);
            }
            self.list.append(&line);
        }
        if s.locked {
            let unlock = gtk::Button::builder()
                .label("Unlock…")
                .tooltip_text("Enter the password of this document")
                .halign(gtk::Align::Start)
                .css_classes(["suggested-action"])
                .build();
            unlock.update_property(&[gtk::accessible::Property::Label("Unlock")]);
            let me = self.me.clone();
            unlock.connect_clicked(move |_| {
                if let Some(preview) = me.upgrade() {
                    let path = preview.state.borrow().path.clone();
                    if let Some(hooks) = &*preview.hooks.borrow() {
                        (hooks.unlock)(&path);
                    }
                }
            });
            self.list.append(&unlock);
        }
        if s.properties.pages > 0 && !s.showing_image {
            self.page_label
                .set_label(&page_text(s.page, s.properties.pages));
            self.page_label.set_visible(true);
        }
    }

    /// The wheel (or a touchpad) moved by `delta`: the page turns. The library calls this
    /// too for a wheel that GTK still sends to the cover below, because the pointer has not
    /// moved since the card opened.
    pub fn wheel(&self, delta: f64, is_wheel: bool) {
        let step = if is_wheel { 1.0 } else { TOUCHPAD_STEP };
        let moved = {
            let mut s = self.state.borrow_mut();
            let pages = s.properties.pages;
            if !s.open || pages == 0 {
                return;
            }
            let steps = wheel_steps(&mut s.wheel, delta, step);
            let page = turn(s.page, steps, pages);
            let moved = page != s.page || (steps != 0 && s.showing_image);
            s.page = page;
            s.showing_image = false;
            moved
        };
        if moved {
            let (page, pages) = {
                let s = self.state.borrow();
                (s.page, s.properties.pages)
            };
            self.page_label.set_label(&page_text(page, pages));
            self.page_label.set_visible(true);
            if let Some(editor) = &*self.editor.borrow() {
                editor.set_page(page);
            }
            self.request();
        }
    }

    /// Connects the card to the library around it.
    pub fn set_hooks(&self, hooks: Hooks) {
        *self.hooks.borrow_mut() = Some(Rc::new(hooks));
    }

    /// The document at `path` was written by someone else: the card reads it again the next
    /// time it opens for it.
    pub fn file_changed(&self, path: &Path) {
        let mut stale = self.stale.borrow_mut();
        if !stale.iter().any(|p| p == path) {
            stale.push(path.to_path_buf());
        }
    }

    /// The document's password was given: the card reads it again.
    pub fn unlocked(&self) {
        {
            let mut s = self.state.borrow_mut();
            if !s.open || !s.locked {
                return;
            }
            s.locked = false;
            s.reload = true;
        }
        self.refresh_panel();
        self.request();
    }

    /// The pencil: the same panel, at the same size, turns into the property editor.
    fn begin_edit(&self) {
        if self.editor.borrow().is_some() {
            return;
        }
        let start = {
            let s = self.state.borrow();
            if !s.open || s.locked || s.properties.pages == 0 {
                return;
            }
            let settings = self.settings.borrow();
            propedit::Start {
                path: s.path.clone(),
                name: s.name.clone(),
                properties: s.properties.clone(),
                tags: settings.tags(&s.path),
                known_tags: settings.all_tags(),
                cover: settings.cover(&s.path),
                page: s.page,
                collections: {
                    let member = settings.collections_of(&s.path);
                    settings
                        .collections()
                        .iter()
                        .map(|c| (c.name.clone(), member.contains(&c.name)))
                        .collect()
                },
            }
        };
        let Some(hooks) = self.hooks.borrow().clone() else {
            return;
        };
        let me = self.me.clone();
        let form = propedit::Form::new(
            start,
            propedit::Env {
                settings: self.settings.clone(),
                passwords: self.passwords.clone(),
                hooks,
            },
            move |done| {
                if let Some(preview) = me.upgrade() {
                    preview.end_edit(done);
                }
            },
        );
        self.edit_page.append(form.header());
        self.edit_page.append(form.body());
        self.panel_stack.set_visible_child_name("edit");
        form.focus();
        *self.editor.borrow_mut() = Some(form);
    }

    /// Takes the editor out of the panel and shows the read-only view again.
    fn drop_editor(&self) {
        let Some(form) = self.editor.borrow_mut().take() else {
            return;
        };
        while let Some(child) = self.edit_page.first_child() {
            self.edit_page.remove(&child);
        }
        self.panel_stack.set_visible_child_name("read");
        // The editor may be in the middle of one of its own calls: it goes later.
        glib::idle_add_local_once(move || drop(form));
    }

    /// The editor is over: cancelled, or saved (then the panel shows the new values).
    fn end_edit(&self, done: propedit::Done) {
        self.drop_editor();
        let propedit::Done::Saved(draft) = done else {
            return;
        };
        let path = {
            let mut s = self.state.borrow_mut();
            if !s.open {
                return;
            }
            s.properties = draft.after;
            // The worker reads the file again, so that the panel has what is really in it.
            s.reload = true;
            s.announce = true;
            s.path.clone()
        };
        self.stale.borrow_mut().retain(|p| *p != path);
        self.refresh_panel();
        self.request();
    }

    /// Asks the worker for the page now wanted; whatever it was drawing before is dropped.
    fn request(&self) {
        let job = {
            let mut s = self.state.borrow_mut();
            s.serial += 1;
            s.waiting = true;
            Job {
                serial: s.serial,
                path: s.path.clone(),
                page: s.page,
                room: s.room,
                password: props::password_for(&self.passwords, &s.path),
                reload: std::mem::take(&mut s.reload),
                announce: std::mem::take(&mut s.announce),
            }
        };
        let _ = self.jobs.send(job);
        self.start_polling();
    }

    /// Picks up what the worker has finished, about 30 times a second while anything is due.
    fn start_polling(&self) {
        if self.polling.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let Some(preview) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            preview.collect();
            if preview.state.borrow().waiting {
                glib::ControlFlow::Continue
            } else {
                preview.polling.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    fn collect(&self) {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::Opened(path, properties) => {
                    let current = {
                        let mut s = self.state.borrow_mut();
                        let current = s.open && s.path == path;
                        if current {
                            s.properties = properties;
                        }
                        current
                    };
                    // While the properties are edited the panel is the editor's.
                    if current && self.editor.borrow().is_none() {
                        self.refresh_panel();
                    }
                }
                Reply::Locked(path) => {
                    let current = {
                        let mut s = self.state.borrow_mut();
                        let current = s.open && s.path == path;
                        if current {
                            s.locked = true;
                        }
                        current
                    };
                    if current {
                        self.refresh_panel();
                    }
                }
                Reply::Page { serial, result } => {
                    let mut s = self.state.borrow_mut();
                    if serial != s.serial {
                        continue;
                    }
                    s.waiting = false;
                    match result {
                        // A cover picture stays on show until the wheel turns a page.
                        Ok(_) if s.showing_image || !s.open => {}
                        Ok(page) => {
                            let fit = s.plan.map(|p| p.fit);
                            drop(s);
                            // The sharp page replaces the cover's picture (or the last page) at
                            // the size it was expected at, so nothing moves. Only a page of
                            // another shape (one the wheel turned to) changes the picture's
                            // size.
                            self.page_picture.set_paintable(Some(&texture(&page)));
                            self.page_picture.set_visible(true);
                            self.art_picture.set_visible(false);
                            if let Some(fit) = fit {
                                let aspect = f64::from(page.width) / f64::from(page.height.max(1));
                                self.morph_to(fit_aspect(aspect, fit), MORPH_MS);
                            }
                        }
                        Err(e) if e == "locked" => {}
                        Err(e) => eprintln!("redsnout-editor: no preview page: {e}"),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: (f64, f64) = (1000.0, 800.0);

    fn inside(rect: Rect, bounds: (f64, f64)) -> bool {
        rect.x >= -0.001
            && rect.y >= -0.001
            && rect.right() <= bounds.0 + 0.001
            && rect.bottom() <= bounds.1 + 0.001
    }

    fn placed(cover: Rect, bounds: (f64, f64), aspect: f64) -> (Plan, Placement) {
        let plan = plan(cover, bounds);
        let p = place(cover, bounds, &plan, fit_aspect(aspect, plan.fit));
        (plan, p)
    }

    #[test]
    fn a_cover_in_the_middle_grows_in_all_directions() {
        let cover = Rect::new(300.0, 250.0, 180.0, 254.0);
        let (plan, p) = placed(cover, BOUNDS, cover.w / cover.h);
        assert!(!plan.panel_left);
        // The page is centred on the cover and 1.75 times its size.
        let (a, b) = (cover.centre(), p.thumb.centre());
        assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01);
        assert!((p.thumb.w - 315.0).abs() < 0.01);
        assert!(p.thumb.x < cover.x && p.thumb.right() > cover.right());
        assert!(p.thumb.y < cover.y && p.thumb.bottom() > cover.bottom());
        assert_eq!(plan.panel, PANEL_WIDTH);
        assert!(inside(p.card, BOUNDS));
    }

    #[test]
    fn a_wide_page_gets_a_wide_picture_on_the_same_centre() {
        let cover = Rect::new(300.0, 250.0, 180.0, 254.0);
        let (plan, p) = placed(cover, BOUNDS, 1148.0 / 797.0);
        assert!((p.thumb.w - plan.fit.0).abs() < 0.01);
        assert!(p.thumb.h < plan.fit.1);
        assert!((p.thumb.w / p.thumb.h - 1148.0 / 797.0).abs() < 1e-9);
        let (a, b) = (cover.centre(), p.thumb.centre());
        assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01);
        // The panel has its own height, whatever the picture's height; the shorter picture is
        // centred on it.
        assert!((p.panel.h - plan.panel_h).abs() < 0.01);
        assert!((p.panel.centre().1 - p.thumb.centre().1).abs() < 0.01);
        assert!(inside(p.card, BOUNDS));
    }

    #[test]
    fn a_tall_page_fits_the_box_by_its_height() {
        let fit = (315.0, 444.5);
        let (w, h) = fit_aspect(0.5, fit);
        assert!((h - 444.5).abs() < 1e-9 && (w - 222.25).abs() < 1e-9);
        assert_eq!(fit_aspect(f64::NAN, fit), fit);
        assert_eq!(fit_aspect(0.0, fit), fit);
    }

    #[test]
    fn a_cover_at_the_right_edge_puts_the_panel_on_the_left() {
        let cover = Rect::new(800.0, 250.0, 180.0, 254.0);
        let (plan, p) = placed(cover, BOUNDS, 0.71);
        assert!(plan.panel_left);
        assert!(p.panel.right() <= p.thumb.x);
        assert!(inside(p.card, BOUNDS));
    }

    #[test]
    fn a_cover_at_the_bottom_or_top_shifts_the_card_only_as_far_as_needed() {
        let cover = Rect::new(300.0, 560.0, 180.0, 254.0);
        let (_, p) = placed(cover, BOUNDS, 0.71);
        assert!(p.thumb.centre().1 < cover.centre().1);
        assert!((p.card.bottom() - (BOUNDS.1 - EDGE)).abs() < 0.01);
        let cover = Rect::new(300.0, 12.0, 180.0, 254.0);
        let (_, p) = placed(cover, BOUNDS, 0.71);
        assert!((p.card.y - EDGE).abs() < 0.01);
        assert!(inside(p.card, BOUNDS));
    }

    #[test]
    fn every_cover_position_stays_inside() {
        for x in (12..820).step_by(41) {
            for y in (12..560).step_by(37) {
                for aspect in [0.5, 0.71, 1.44, 3.0] {
                    let cover = Rect::new(f64::from(x), f64::from(y), 180.0, 254.0);
                    let (_, p) = placed(cover, BOUNDS, aspect);
                    assert!(inside(p.card, BOUNDS), "{cover:?} {p:?}");
                    assert!(inside(p.thumb, BOUNDS) && inside(p.panel, BOUNDS));
                }
            }
        }
    }

    #[test]
    fn a_narrow_window_drops_the_panel_and_keeps_the_page_inside() {
        let bounds = (360.0, 700.0);
        let cover = Rect::new(12.0, 20.0, 162.0, 229.0);
        let (plan, p) = placed(cover, bounds, 0.71);
        assert_eq!(plan.panel, 0.0);
        assert!(inside(p.card, bounds));
    }

    #[test]
    fn a_short_window_shrinks_the_page() {
        let bounds = (1000.0, 400.0);
        let cover = Rect::new(100.0, 50.0, 180.0, 254.0);
        let (plan, p) = placed(cover, bounds, 0.71);
        assert!(plan.fit.1 < cover.h * GROWTH);
        assert!(inside(p.card, bounds));
    }

    #[test]
    fn the_panel_has_one_size_whatever_the_page() {
        let cover = Rect::new(300.0, 250.0, 180.0, 254.0);
        let (plan, a) = placed(cover, BOUNDS, 0.71);
        let (_, b) = placed(cover, BOUNDS, 1148.0 / 797.0);
        assert_eq!((a.panel.w, a.panel.h), (b.panel.w, b.panel.h));
        assert_eq!(a.panel.w, PANEL_WIDTH);
        assert_eq!(plan.panel_h, PANEL_HEIGHT);
    }

    #[test]
    fn a_taller_picture_has_the_top_of_the_panel_on_its_top() {
        // A short window makes the page small; use a tall box instead: a wide room.
        let bounds = (1400.0, 1200.0);
        let cover = Rect::new(300.0, 300.0, 180.0, 400.0);
        let plan = plan(cover, bounds);
        let p = place(cover, bounds, &plan, fit_aspect(0.5, plan.fit));
        assert!(p.thumb.h > plan.panel_h);
        assert!((p.panel.y - p.thumb.y).abs() < 0.01);
        assert!(inside(p.card, bounds));
    }

    #[test]
    fn the_picture_goes_from_the_cover_to_its_place_in_one_motion() {
        // A wide page: the picture ends wider than the cover and shorter than it.
        let cover = Rect::new(300.0, 250.0, 180.0, 254.0);
        let (_, p) = placed(cover, BOUNDS, 1148.0 / 797.0);
        assert_eq!(morph_rect(cover, p.thumb, 0.0), cover);
        assert_eq!(morph_rect(cover, p.thumb, 1.0), p.thumb);
        let mut last = morph_rect(cover, p.thumb, 0.0);
        for i in 1..=40 {
            let r = morph_rect(cover, p.thumb, f64::from(i) / 40.0);
            // Width only grows, height only shrinks, and neither passes its final value.
            assert!(r.w >= last.w && r.w <= p.thumb.w + 1e-9);
            assert!(r.h <= last.h && r.h >= p.thumb.h - 1e-9);
            last = r;
        }
        // A tall page: both only grow.
        let (_, p) = placed(cover, BOUNDS, 0.71);
        let mut last = cover;
        for i in 1..=40 {
            let r = morph_rect(cover, p.thumb, f64::from(i) / 40.0);
            assert!(r.w >= last.w && r.h >= last.h);
            assert!(r.w <= p.thumb.w + 1e-9 && r.h <= p.thumb.h + 1e-9);
            last = r;
        }
    }

    #[test]
    fn the_panel_follows_the_edge_of_the_picture() {
        let cover = Rect::new(300.0, 250.0, 180.0, 254.0);
        let (plan, p) = placed(cover, BOUNDS, 0.71);
        assert_eq!(panel_shift(p.thumb, p.thumb, plan.panel_left), (0.0, 0.0));
        let (dx, dy) = panel_shift(cover, p.thumb, false);
        assert!((dx - (cover.right() - p.thumb.right())).abs() < 1e-9);
        assert!(dy.abs() < 1e-9);
        let (dx, _) = panel_shift(cover, p.thumb, true);
        assert!((dx - (cover.x - p.thumb.x)).abs() < 1e-9);
        assert!(panel_opacity(0.0) == 0.0 && panel_opacity(1.0) == 1.0);
        assert!(shadow_opacity(0.0) == 0.0 && shadow_opacity(1.0) == 1.0);
    }

    #[test]
    fn the_cover_of_a_wide_page_shows_its_right_half() {
        // The picture is the right half (aspect 0.72) in a frame of 180 x 254.
        let view = cover_view(FRONT, 574.0 / 797.0, 180.0 / 254.0);
        assert!(view.u0 > 0.5 && view.u0 < 0.51);
        assert!(view.u1 < 1.0 && view.u1 > 0.99);
        assert_eq!((view.v0, view.v1), (0.0, 1.0));
        // The same shape needs no cutting; a wider frame cuts the top and bottom.
        assert_eq!(cover_view(FRONT, 0.7, 0.7), FRONT);
        let wide = cover_view(Region::FULL, 0.5, 1.0);
        assert!(wide.v0 > 0.0 && wide.v1 < 1.0 && wide.u0 == 0.0 && wide.u1 == 1.0);
        // Nonsense changes nothing.
        assert_eq!(cover_view(FRONT, f64::NAN, 1.0), FRONT);
    }

    fn close(a: Region, b: Region) -> bool {
        [a.u0 - b.u0, a.u1 - b.u1, a.v0 - b.v0, a.v1 - b.v1]
            .iter()
            .all(|d| d.abs() < 1e-9)
    }

    #[test]
    fn the_cover_page_unfolds_to_the_whole_page() {
        // A tall page shown on a cover of the same shape: whole page from start to end.
        let v = opening_views(Region::FULL, 0.7, 0.7, 0.7, 0.7);
        assert!(close(v.art.0, Region::FULL) && close(v.art.1, Region::FULL));
        assert_eq!(v.page, v.art);
        // A wide back-and-front cover: the front at first, the whole spread in the end.
        let v = opening_views(FRONT, 0.7, 1.4, 1.4, 0.7);
        assert!(close(v.art.0, FRONT) && close(v.art.1, Region::FULL));
    }

    #[test]
    fn another_page_keeps_the_cover_uncut_and_unstretched() {
        // The cover is a wide spread (1.4), the page left on is tall (0.75): the cover's
        // picture keeps its front, cut to the final shape, and never shows the spine.
        let v = opening_views(FRONT, 0.7, 1.4, 0.75, 0.7);
        assert!(close(v.art.0, FRONT));
        let end = v.art.1;
        assert!(end.u0 >= 0.5 - 1e-9 && end.u1 <= 1.0 + 1e-9);
        // What it shows at the end is as wide over high as the final picture.
        let shown = (end.u1 - end.u0) * 1.4 / (end.v1 - end.v0);
        assert!((shown - 0.75).abs() < 1e-9);
        // The page itself comes as if it had been the cover, and ends whole.
        assert!(close(v.page.0, cover_view(Region::FULL, 0.75, 0.7)));
        assert!(close(v.page.1, Region::FULL));
    }

    #[test]
    fn the_stage_shows_the_region_and_the_whole_page_in_the_end() {
        let size = (315.0, 219.0);
        // The whole page on show: nothing moves.
        assert_eq!(
            stage_transform(Region::FULL, size),
            ((0.0, 0.0), (1.0, 1.0))
        );
        // The right half on show: the page is twice as wide and its left half is off.
        let ((tx, ty), (sx, sy)) = stage_transform(FRONT, size);
        assert_eq!((sx, sy), (2.0, 1.0));
        assert!((tx + size.0).abs() < 1e-9 && ty == 0.0);
        // In between, the region is between the two.
        let mid = FRONT.lerp(Region::FULL, 0.5);
        assert_eq!((mid.u0, mid.u1), (0.25, 1.0));
    }

    #[test]
    fn the_heading_is_the_title_or_else_the_name() {
        let mut p = Properties::default();
        assert_eq!(heading(&p, "Report"), "Report");
        p.title = Some(String::new());
        assert_eq!(heading(&p, "Report"), "Report");
        p.title = Some("Annual Report".into());
        assert_eq!(heading(&p, "Report"), "Annual Report");
    }

    #[test]
    fn only_the_properties_the_file_has_are_listed() {
        let none = rows(&Properties::default(), "/a/b");
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].label, "Folder");
        assert!(none[0].dim);
        let p = Properties {
            author: Some("Ada".into()),
            keywords: Some("x, y".into()),
            pages: 12,
            ..Properties::default()
        };
        let labels: Vec<_> = rows(&p, "/a").iter().map(|r| r.label).collect();
        assert_eq!(labels, ["Author", "Keywords", "Pages", "Folder"]);
    }

    #[test]
    fn pages_turn_inside_the_document() {
        assert_eq!(page_text(4, 162), "Page 5 of 162");
        assert_eq!(turn(0, -1, 10), 0);
        assert_eq!(turn(9, 3, 10), 9);
        assert_eq!(turn(3, 2, 10), 5);
        assert_eq!(turn(0, 5, 1), 0);
    }

    #[test]
    fn the_touchpad_adds_up_to_whole_pages() {
        let mut acc = 0.0;
        assert_eq!(wheel_steps(&mut acc, 1.0, 1.0), 1);
        assert_eq!(wheel_steps(&mut acc, -1.0, 1.0), -1);
        let mut acc = 0.0;
        assert_eq!(wheel_steps(&mut acc, 20.0, 30.0), 0);
        assert_eq!(wheel_steps(&mut acc, 20.0, 30.0), 1);
        assert!((acc - 10.0).abs() < 1e-9);
    }
}
