//! The page view: the document's pages in one of three views. In the scrolling view all pages
//! stand in one column; in the single and double views only the current page, or the current
//! two facing pages, are shown, and changing page replaces them. The zoom is either "fit" (the
//! page, or the spread, fits the window; in the scrolling view the page width does) or a
//! chosen size. The engine draws the pages in the background at the zoom in use; only pages on
//! screen (and a few around them) are drawn and kept.
//!
//! Clicking a paragraph starts typing into it. Each change goes to the engine as one paragraph
//! edit (the previous draft is undone first, so one visit to a paragraph is one undo step) and
//! the page is drawn again; the engine's text layer then says where the cursor goes.
//!
//! A search gathers every page's text layer from the engine in the background, after the
//! pictures on screen, and marks each match on its page with a see-through colour. The side
//! panel's small page pictures (thumbnails) come from the same engine queue, after the pages
//! on screen.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use pdfcraft_engine::{
    BoxSpec, DocId, Edit, FontFamily, FontSubstitute, JobDone, LabelStyle, MarkKind, PageBox,
    Session,
};
use pdfcraft_render::{FontInfo, RenderRequest, RenderedPage, RequestKind, Tile};

use crate::editing::{
    ActiveStyle, Draft, Format, FormatChange, FormatOutcome, INDENT_STEP_PT, Letter,
    ParagraphFormat, Placement, Preview, PreviewGlyph, StyleRange, Vertical, being_written,
    expand_ligatures, font_family, formats_from_runs, page_letters, readable_font, unchanged_range,
};
use crate::fontnote;
use crate::headfoot::HeadFoot;
use crate::newdoc::NewDocSpec;
use crate::pagemap::{self, PageMap};
use crate::pagesetup;
use crate::pictures::{self, Corner};
use crate::refind;
use crate::search::{self, Hit, OutlineEntry, Results};
use crate::span::{Jump, Move, Part, Place, Span, nearest_box};
use crate::spellcheck::SpellChecker;
use crate::trace;

mod links;
mod objects;
mod painter;
mod picture_tools;
mod rulers;
mod shapes;
mod zoom;

pub use objects::ObjectInfo;
pub use shapes::{ShapeChange, ShapeInfo, ShapeTool};

mod drive;
pub use drive::OrganizeStep;

/// Screen pixels per PDF point at 100 % (a point is 1/72 inch, a screen pixel 1/96).
const PX_PER_POINT: f64 = 96.0 / 72.0;
/// Space around and between pages, in screen pixels.
const GAP: i32 = 12;
/// Pages drawn ahead of the visible ones, in each direction.
const AHEAD: usize = 2;
/// Pages further than this from the visible ones give their picture back to save memory.
const KEEP: usize = 6;
/// How much memory the pictures of the pages kept around may take, in bytes. At high zoom a
/// page's picture is large, so fewer pages around the visible ones are kept.
const PICTURE_BUDGET: f64 = 256.0 * 1024.0 * 1024.0;
/// The most pixels one page's picture may have (about 96 MB; a letter-size page at 500 % on a
/// normal screen fits). Beyond it a page is drawn at this size and stretched, so a very high
/// zoom on a sharp screen cannot run out of memory.
const MAX_PAGE_PIXELS: f64 = 24_000_000.0;
/// The zoom's limits and the factor of one zoom step (1.0 is 100 %).
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 5.0;
const ZOOM_STEP: f64 = 1.25;
/// How far outside a paragraph's box a click still opens it, in points.
const CLICK_SLACK: f64 = 2.0;
/// Typing has paused when no key came for this long.
const TYPING_PAUSE: Duration = Duration::from_millis(700);
/// The most characters one paste takes. Measured in a new document (12 pt Helvetica): 100 000
/// characters fill 26 pages in about 4 seconds, 200 000 fill 51 pages in 16 seconds, 500 000 fill
/// 130 pages in 2 minutes with the window frozen. Each page the text runs on to is one step of
/// the engine's history, which keeps 500.
const PASTE_LIMIT: usize = 100_000;
/// How far from any text a click on a blank part of a page still puts the cursor there, in
/// points. (On a page that keeps its margins, one made in Redsnout Editor, any distance does.)
const CLICK_REACH: f64 = 90.0;
/// Marks the engine requests for thumbnails, so their pictures are told apart from the pages'.
const THUMB_TAG: u64 = 1 << 40;
/// Marks a request for the letters of a page the selection across paragraphs runs through;
/// the lower bits say which state of those pages it is for (see `span_gen`).
const SPAN_TAG: u64 = 1 << 41;
/// Marks a request for one part of a page's picture (see [`Parts`]); the lower bits say which
/// state of the document it is for (see `OpenDoc::epoch`).
const PART_TAG: u64 = 1 << 42;
/// Marks a request for the letters of a page clicked where no paragraph is, to tell whether
/// the click was on text that can't be edited (see [`PageView::tell_uneditable`]).
const PROBE_TAG: u64 = 1 << 43;
/// The engine's largest part of a picture, in device pixels each way.
const MAX_PART: u32 = 4096;
/// No part is made lower than this, in device pixels: each part costs the engine a fixed time.
const MIN_PART: u32 = 96;
/// How long the next typed draft waits, at most, for the picture of the draft before it.
const PICTURE_WAIT: Duration = Duration::from_millis(300);
/// An Up or Down press, or typed text, that waits for the letters of the paragraph being typed
/// into (see `step_vertically`).
enum Held {
    /// The step, and whether Shift was held.
    Step(bool, Move),
    Text(String),
}

/// How long Up and Down presses typed before the paragraph's letters are known wait for them
/// at most (see `step_vertically`).
const HELD_STEPS_WAIT: Duration = Duration::from_secs(1);
/// How long letters typed right after a click wait at most for the clicked paragraph's letters,
/// which place the caret (see `type_text`).
const HELD_CLICK_WAIT: Duration = Duration::from_secs(3);
/// How long after going to a match the view keeps putting it in sight while the pages' new
/// sizes settle.
const REVEAL_TIME: Duration = Duration::from_secs(1);
/// Search marks: see-through yellow with an orange edge, the current
/// match in a stronger orange-red. Pages are white in every theme, so these always show.
const MARK_FILL: [f64; 4] = [1.0, 0.922, 0.231, 0.40];
const MARK_EDGE: [f64; 4] = [0.961, 0.486, 0.0, 0.50];
const ACTIVE_FILL: [f64; 4] = [1.0, 0.439, 0.263, 0.55];
const ACTIVE_EDGE: [f64; 4] = [1.0, 0.341, 0.133, 1.0];

type Callback = Box<dyn Fn()>;
/// Current page, page count, view, whether the zoom is "fit", and the zoom.
type ViewState = (usize, usize, ViewMode, bool, f64);
type ErrorCallback = Box<dyn Fn(&str, bool)>;
type ThumbnailCallback = Box<dyn Fn(usize, &gdk::Texture)>;
type PageCallback = Box<dyn Fn(usize)>;
type PagesCallback = Box<dyn Fn(&PageMap)>;
type OrganizeCallback = Box<dyn Fn(&OrganizeStep)>;
/// What the search-change callback was last told: match count, current match, still searching.
type SearchState = (usize, Option<usize>, bool);

/// How the pages are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// All pages in one column that scrolls.
    Scroll,
    /// One page at a time.
    Single,
    /// Two facing pages at a time: pages 1 and 2, 3 and 4, ...; an odd last page alone.
    Double,
}

/// The zoom asked for: fit the window, the page's own size, or a size (1.0 is 100 %).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Zoom {
    Fit,
    /// 100 %, or the window's width where the page is wider than that.
    Natural,
    Manual(f64),
}

/// Live rubber-band rectangle while dragging out a new text box: `(page, x0, y0, x1, y1)` pt.
type TextBoxDrag = (usize, f64, f64, f64, f64);

pub struct PageView {
    stack: gtk::Stack,
    scroller: gtk::ScrolledWindow,
    rulers: rulers::Rulers,
    column: gtk::Box,
    /// The rows of the column: one page each, or two facing pages in the double view.
    rows: RefCell<Vec<gtk::Box>>,
    error: adw::StatusPage,
    /// Shown while a document opens, if that takes more than a moment.
    spinner: adw::Spinner,
    /// Shown over the pages while the page in view has no picture yet, if that takes more than a
    /// moment: a page of large photographs (the first page of the largest books) stayed blank
    /// and white for 4 to 10 seconds with no sign that anything was coming.
    page_spinner: gtk::Box,
    /// The page spinner shows if the page in view still has no picture when this runs out.
    page_spinner_due: Cell<bool>,
    doc: RefCell<Option<OpenDoc>>,
    mode: Cell<ViewMode>,
    zoom: Cell<Zoom>,
    /// The zoom in use now (for "fit", worked out from the window's size); 1.0 is 100 %.
    factor: Cell<f64>,
    /// Room kept free at the bottom for a bar floating over the view, in screen pixels.
    bottom_inset: Cell<i32>,
    /// The page shown in the single view, or the left page of the spread in the double view.
    current: Cell<usize>,
    /// In the scrolling view: the page that was gone to, and the scroll position that put it
    /// at the top. It stays the current page until the view is scrolled some other way (the
    /// last pages cannot reach the top, so the position alone would name an earlier page).
    jump: Cell<Option<(usize, f64)>>,
    layout_queued: Cell<bool>,
    /// What the view-change callback was last told: current page, page count, view, fit,
    /// zoom.
    told: Cell<Option<ViewState>>,
    /// The paragraph being typed into.
    edit: RefCell<Option<Editing>>,
    /// The picture selected, if any (never together with a paragraph being typed into).
    picture: RefCell<Option<Selected>>,
    /// The drawn shape selected, if any (a line or a box of the page; never together with a
    /// picture or a paragraph being typed into).
    drawing: RefCell<Option<Drawing>>,
    /// The text selected across paragraphs, if any (never together with a paragraph being
    /// typed into, a picture or a drawn shape).
    span: RefCell<Option<Span>>,
    /// After the first Backspace at the start of a list item (the marker is gone, the text
    /// stays in place): the undo depth and the caret's place, so that the next Backspace there
    /// moves the text out to the margin, and only the one after that joins it to the paragraph
    /// above.
    list_step: Cell<Option<(usize, CaretPlace)>>,
    /// After Enter at the end of a heading: the page and paragraph of the heading, and how the
    /// body paragraph typed after it is set (its gap, its first row's start, its alignment).
    next_body: Cell<Option<(usize, usize, pdfcraft_engine::NextBody)>>,
    /// A drag or Shift and a click that left the paragraph being typed into before the page's
    /// letters were those of what was typed: the page and the point (in points) to select on
    /// to once they are.
    span_wanted: Cell<Option<(usize, f64, f64)>>,
    /// The x a run of Up and Down presses aims for, and the place (page, paragraph, byte) the
    /// last of them left the caret at: it counts only while the caret is still there.
    goal_x: Cell<Option<(f64, CaretPlace)>>,
    /// A caret that went into a paragraph whose letters were not known yet, and the x it
    /// should stand at once they are.
    goal_wait: Cell<Option<(f64, CaretPlace)>>,
    /// Up and Down presses (with whether Shift was held) that came while the letters of the
    /// paragraph being typed into were not those of what it holds, and what was typed after
    /// them: they wait for the letters (see `take_text`), so that the presses find the row
    /// above or below and keep their column, instead of taking the caret to the paragraph's
    /// start or end.
    held_steps: RefCell<Vec<Held>>,
    /// The history's length and the caret's place right after Enter split a paragraph: while
    /// both still hold, Backspace there takes the split back (it puts the paragraph back as it
    /// was, which joining the two halves could not).
    split_mark: Cell<Option<(usize, CaretPlace)>>,
    /// The history's length and the caret's place right after a Backspace took the last letter of
    /// the paragraph that starts a page and the caret went to the end of the one before it. The
    /// break between the two (the space where a wrap at the page foot cut the text) is a letter
    /// of the text typed, with no letter of its own on the page: while both still hold, the
    /// next Backspace takes that and nothing else.
    owed_break: Cell<Option<(usize, CaretPlace)>>,
    /// Counts the changes made to the pages while text stayed selected across paragraphs:
    /// letters asked for before the latest one are of pages as they no longer are.
    span_gen: Cell<u64>,
    /// A click on page `.0` at (`.1`, `.2`) points, on no paragraph and with the document's
    /// notice about text that can't be edited not shown yet: waits for the page's letters.
    text_probe: Cell<Option<(usize, f64, f64)>>,
    /// A drag is moving the end of the text selected across paragraphs.
    span_drag: Cell<bool>,
    /// Where the button went down on no paragraph and no picture (page, x and y in points): a
    /// drag from there selects text, starting at the letter nearest that point.
    blank_press: Cell<Option<(usize, f64, f64)>>,
    /// Where the cursor was when the picture that is selected was placed: typing goes on there
    /// when there is text under the picture.
    typed_at: RefCell<Option<TypedAt>>,
    /// A page that lost text: once nothing is being typed into it or the page after it, the
    /// room at its foot is filled from the next page (see `pull_back`).
    pull_due: Cell<Option<usize>>,
    /// A page that gained text: once nothing is being typed into it or the page after it, what
    /// overflows it moves on to the next page (see `push_on`).
    push_due: Cell<Option<usize>>,
    /// How low the content of each page went (points above its lower edge) when the caret first
    /// came to it, or right before text was pushed on to it: what is no lower than that has not
    /// overflowed, whatever is typed (see `push_on`). Forgotten on undo and redo.
    page_foot: RefCell<std::collections::BTreeMap<usize, f64>>,
    /// The document's change count right after the deletion that made `pull_due`, or after the
    /// last pull that followed it: a pull made while it still stands is one undo step with it.
    pull_after: Cell<Option<u64>>,
    /// Where the pointer is during a picture drag, in the scrolling area's own pixels (it stays
    /// true when the view scrolls under it), and the timer that scrolls the view while the
    /// picture is held near its top or bottom edge.
    drag_pointer: Cell<Option<(f64, f64)>>,
    drag_scroll: RefCell<Option<glib::SourceId>>,
    /// See-through layer over the edited page (or the page of the selected picture) that
    /// draws the cursor or the picture's frame and takes the keys.
    cursor_layer: gtk::DrawingArea,
    im: gtk::IMMulticontext,
    /// How much of the cursor shows while it blinks: 1 whole, 0 nothing.
    cursor_light: Cell<f64>,
    /// When the cursor's blink last started anew.
    blink_start: Cell<Instant>,
    /// The cursor was put in the text nearest to a click beside it, not on it.
    beside: Cell<bool>,
    /// The font and size text starts in on a page without any.
    new_text: Cell<(FontFamily, f64)>,
    blink: RefCell<Option<glib::SourceId>>,
    /// The cursor stopped blinking after the system's blink timeout and stays lit.
    blink_rests: Cell<bool>,
    /// Runs out when typing has paused: then the page is filled from the next one, if the
    /// paragraph got shorter.
    pull_pause: RefCell<Option<glib::SourceId>>,
    apply_queued: Cell<bool>,
    /// The draft the engine is working on in another thread, if any, and that thread.
    job: RefCell<Option<Job>>,
    worker: RefCell<Option<JobSender>>,
    pumping: Cell<bool>,
    /// Called after anything that changes what Undo, Redo or Save can do.
    on_change: RefCell<Option<Callback>>,
    /// Called when the current page, the page count, the view or the zoom changes.
    on_view_change: RefCell<Vec<Callback>>,
    /// Called with a message when an edit or a save fails.
    on_error: RefCell<Option<ErrorCallback>>,
    /// The last message reported, and when it was last reported: see [`Self::report`].
    last_report: RefCell<Option<(String, Instant)>>,
    /// The search in the document, if one is running or done.
    search: RefCell<Option<Results>>,
    /// When the search started, until all pages are searched (for the log).
    search_started: Cell<Option<Instant>>,
    search_told: Cell<Option<SearchState>>,
    on_search_change: RefCell<Option<Callback>>,
    /// A match to keep in sight: its page, its box in page points, and until when.
    reveal: Cell<Option<(usize, [f64; 4], Instant)>>,
    /// Thumbnails asked for and not delivered yet: page and device pixels per point.
    thumbs: RefCell<Vec<(usize, f32)>>,
    on_thumbnail: RefCell<Vec<ThumbnailCallback>>,
    /// Called with a page's number after an edit, undo or redo changed it.
    on_page_changed: RefCell<Vec<PageCallback>>,
    /// Called after pages were deleted, moved or added (or that was undone or redone).
    on_pages_changed: RefCell<Vec<PagesCallback>>,
    /// The Organize Pages view's part of a drive script.
    on_drive_organize: RefCell<Option<OrganizeCallback>>,
    /// In-app rich clipboard (plain text + per-character formatting) alongside the system clipboard.
    rich_clip: RefCell<Option<(String, Vec<Format>)>>,
    /// The picture copied last, to paste again (see `own_picture_on_clipboard`).
    picture_clip: RefCell<Option<objects::PictureClip>>,
    /// Pages of documents that keep no margins whose text a picture pushed on to the next page.
    pushed_by_picture: RefCell<std::collections::BTreeSet<usize>>,
    /// Pages of documents that keep no margins whose text typing pushed on to the next page: only
    /// those are filled from the next page again, and only with what lies above the paragraph that
    /// opened the next page before (the start of its text, when it had one): a page that ended
    /// short on its own (or where the document's author ended it) is left as it is when a
    /// deletion makes room.
    pushed_text: RefCell<std::collections::BTreeMap<usize, Option<String>>>,
    /// Inline spell-check wavy underlines while editing text (ON by default).
    spellcheck_enabled: Cell<bool>,
    /// The picture of the page just being edited, kept while its paragraph is opened again.
    kept_picture: RefCell<Option<KeptPicture>>,
    /// The paragraph is being opened again after undo, redo, saving or a deletion (see
    /// `cursor_back`): the picture kept from the one before goes on.
    reopening: Cell<bool>,
    /// "Add Text Box" click/drag tool mode.
    add_text_mode: Cell<bool>,
    /// The shape the next drag draws, the one being drawn, and the look of the next one.
    shape_tool: Cell<Option<ShapeTool>>,
    shape_drag: Cell<Option<shapes::ShapeDrag>>,
    shape_style: Cell<shapes::ShapeStyle>,
    /// The look "Copy formatting" picked up, and whether it waits for a selection.
    copied: RefCell<Option<painter::Copied>>,
    painting: Cell<bool>,
    /// A link pressed on, followed if the press ends without becoming a drag.
    link_due: RefCell<Option<pdfcraft_engine::LinkItem>>,
    /// The tool that picks whole paragraphs, pictures and shapes.
    objects: objects::Objects,
    /// The picture that is open in another program.
    outside: RefCell<Option<picture_tools::Outside>>,
    /// Live rubber-band rectangle while dragging out a new text box: `(page, x0, y0, x1, y1)` pt.
    text_box_drag: Cell<Option<TextBoxDrag>>,
    /// Active right-click context menu popover, kept alive while shown.
    context_menu: RefCell<Option<gtk::Popover>>,
    /// A zoom by the wheel, the touchpad or two fingers (see `zoom.rs`).
    hand_zoom: zoom::HandZoom,
    me: Weak<PageView>,
}

struct OpenDoc {
    session: Session,
    id: DocId,
    /// `None` for a newly created document that has not been saved to disk yet.
    path: Option<PathBuf>,
    pages: Vec<Page>,
    /// Device pixels per point the current pictures are drawn at.
    scale: f32,
    /// How many pages the file on disk has (as opened or last saved).
    saved_pages: usize,
    /// For each edit in the engine's undo history, how it moved pages (`None`: it moved none),
    /// and the same for the redo history. Kept in step by `apply`, `undo` and `redo` below.
    undo_maps: Vec<Option<PageMap>>,
    redo_maps: Vec<Option<PageMap>>,
    /// For each step, whether it belongs to the step before it (content pulled back from the
    /// next page after a deletion): undo and redo take the two together.
    undo_joined: Vec<bool>,
    redo_joined: Vec<bool>,
    /// Where the caret was before and after the typing steps of the history (see `CaretStep`).
    caret_log: Vec<CaretStep>,
    /// How many of the engine's oldest redo steps are not to be offered: a typed paragraph that
    /// was taken back to what the page had (typing and deleting again) stays in the engine's
    /// redo history, but the user never undid it.
    stale_redo: usize,
    /// The letters of each edit in the undo history (and the redo history) that were drawn in
    /// a font that looks different. Kept in step with `undo_maps` and `redo_maps`; the last
    /// of `undo_fonts` belongs to the document's latest change and is what the window warns of.
    undo_fonts: Vec<Vec<FontSubstitute>>,
    redo_fonts: Vec<Vec<FontSubstitute>>,
    /// The pages whose text makes room for added pictures (Reflow), as they are now, and as they
    /// were before each edit in the undo history (and after each in the redo history). The
    /// engine's file does not keep this: a reopened file has every picture in front.
    reflow: Reflow,
    undo_reflow: Vec<Reflow>,
    redo_reflow: Vec<Reflow>,
    /// Counts the changes made to the document: parts of a page's picture asked for before the
    /// latest one are of the page as it no longer is.
    epoch: u64,
    /// The notice that a page is a scan has been shown (once per document).
    scan_told: Cell<bool>,
    /// The notice that a click was on text that can't be edited has been shown (once per
    /// document).
    uneditable_told: Cell<bool>,
    /// Text the latest change pushed under the foot of its page, where it shows nowhere (the
    /// engine's `CutOff`); `None` after an undo or redo.
    last_cut: Option<pdfcraft_engine::CutOff>,
    /// The pages whose notice that text was cut off at their foot has been shown (once a page).
    cut_told: RefCell<std::collections::BTreeSet<usize>>,
    /// Whether each page judged so far reads as English (see [`PageView::page_reads_english`]).
    english: RefCell<std::collections::HashMap<usize, bool>>,
    /// For each page looked at so far, whether it is laid out as a whole (the engine's
    /// `page_is_laid_out`), and whether it had room at its foot then (see `laid_out`).
    set: RefCell<std::collections::HashMap<usize, (bool, bool)>>,
}

/// For each page whose text makes room for pictures: see [`Wrapped`].
type Reflow = std::collections::BTreeMap<usize, Wrapped>;

/// A page whose text makes room for some of its added pictures.
#[derive(Clone)]
struct Wrapped {
    /// Where the text goes back to before it makes room anew.
    base: TextBase,
    /// The added pictures (indexes among the page's added items) the text moves below (Move
    /// Text Below).
    around: std::collections::BTreeSet<usize>,
    /// Those the text flows around, beside them (Wrap Text Around).
    beside: std::collections::BTreeSet<usize>,
}

/// The text of a page as it is without the pictures it makes room for.
#[derive(Clone)]
enum TextBase {
    /// The page's own content before any picture made room on it.
    Kept(pdfcraft_engine::PageLayout),
    /// The text was changed since. The engine works it out from the text as it is, which makes
    /// room for these added pictures where they are.
    Around(std::collections::BTreeSet<usize>),
}

impl Wrapped {
    /// The edits that put the page's text back to `base`, do `change` to its pictures, then make
    /// room for them.
    fn edits(&self, page: usize, change: Option<Edit>) -> Vec<Edit> {
        let (back, base) = match &self.base {
            TextBase::Kept(base) => (None, Some(base.clone())),
            TextBase::Around(pictures) => (
                Some(Edit::StraightenText {
                    page,
                    pictures: pictures.iter().copied().collect(),
                }),
                None,
            ),
        };
        let room = Edit::WrapText {
            page,
            base,
            around: self.around.iter().copied().collect(),
            beside: self.beside.iter().copied().collect(),
            // What goes past the page's foot goes on to the next page afterwards, where the
            // text flows between pages (`OpenDoc::apply` says no where it doesn't).
            leave: true,
        };
        back.into_iter().chain(change).chain([room]).collect()
    }

    /// [`Self::edits`] as one step.
    fn edit(&self, page: usize, change: Option<Edit>) -> Edit {
        let mut edits = self.edits(page, change);
        if edits.len() == 1 {
            return edits.remove(0);
        }
        Edit::Batch {
            label: "Move picture".into(),
            edits,
        }
    }

    /// The pictures the text makes room for.
    fn pictures(&self) -> std::collections::BTreeSet<usize> {
        self.around.union(&self.beside).copied().collect()
    }

    /// Whether the text makes room for added picture `index`.
    fn has(&self, index: usize) -> bool {
        self.around.contains(&index) || self.beside.contains(&index)
    }
}

/// How the selected added picture sits with the text: in front of it, with the text moved below
/// it, or with the text flowing around it. Its name is the `picture-wrap` action's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureWrap {
    Front,
    Below,
    Around,
}

impl PictureWrap {
    pub fn name(self) -> &'static str {
        match self {
            PictureWrap::Front => "front",
            PictureWrap::Below => "below",
            PictureWrap::Around => "around",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [PictureWrap::Front, PictureWrap::Below, PictureWrap::Around]
            .into_iter()
            .find(|w| w.name() == name)
    }
}

/// The page whose own content `edit` rewrites (a paragraph typed into, a picture of the file
/// moved), when that is one Redsnout Editor makes.
fn rewritten_page(edit: &Edit) -> Option<usize> {
    match edit {
        Edit::EditTextBlock { page, .. }
        | Edit::CreateTextBlock { page, .. }
        | Edit::EditPageImage { page, .. }
        | Edit::PullFromNextPage { page }
        | Edit::PushToNextPage { page }
        | Edit::PushToNextPageFrom { page, .. }
        | Edit::PushToNextPageAuto { page }
        | Edit::PushToNextPageAutoFrom { page, .. } => Some(*page),
        Edit::Batch { edits, .. } => edits.first().and_then(rewritten_page),
        _ => None,
    }
}

/// The other pages whose own content `edit` rewrites: a picture of the file moved to another
/// page takes it off one page and draws it on another.
fn also_rewritten(edit: &Edit) -> Vec<usize> {
    match edit {
        Edit::PasteObjects { page, .. } => vec![*page],
        // Content pulled back from the next page rewrites that page too.
        Edit::PullFromNextPage { page }
        | Edit::PushToNextPage { page }
        | Edit::PushToNextPageFrom { page, .. }
        | Edit::PushToNextPageAuto { page }
        | Edit::PushToNextPageAutoFrom { page, .. } => vec![*page + 1],
        Edit::Batch { edits, .. }
            if edits.iter().any(|e| matches!(e, Edit::PasteObjects { .. })) =>
        {
            edits
                .iter()
                .filter_map(|e| match e {
                    Edit::PasteObjects { page, .. } | Edit::EditPageImage { page, .. } => {
                        Some(*page)
                    }
                    _ => None,
                })
                .collect()
        }
        // Text removed across pages: a paragraph edit for each page.
        Edit::Batch { edits, .. } => {
            let first = edits.first().and_then(rewritten_page);
            let mut pages: Vec<usize> = edits
                .iter()
                .filter_map(rewritten_page)
                .filter(|p| Some(*p) != first)
                .collect();
            pages.dedup();
            pages
        }
        _ => Vec::new(),
    }
}

impl OpenDoc {
    /// How many paragraphs after `block` of `page` hold the rest of `text`, the text the engine
    /// has for that one (see `refind::split_into`).
    fn split_into(&self, page: usize, block: usize, text: &str) -> usize {
        let Some(d) = self.session.get(self.id) else {
            return 0;
        };
        let texts: Vec<String> = d
            .text_blocks(page)
            .iter()
            .map(|b| crate::editing::expand_ligatures(&b.reflow_text).to_string())
            .collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        refind::split_into(&texts, block, text)
    }

    /// Whether nothing moves on from `page` to the page after it.
    ///
    /// Not where one of the two draws a picture: a page of a book or a leaflet, laid
    /// out around its photos, banners and coloured panels.
    /// Moved on, a paragraph landed on the next page's banner and pushed that page's own
    /// pictures and exercises off it, six pages long after one typed line in a school book.
    ///
    /// Nor where a page the text would run on to, before one with room at its foot, holds a
    /// picture, a drawn figure or footnotes (`goes_on_to_a_laid_out_page`): a paper's
    /// diagrams came apart over 74 pages after one Backspace.
    ///
    /// An edit that needs more room than such a page has is refused (`keep_text`). A document
    /// written here (it keeps margins) flows whatever it holds.
    fn laid_out_with_pictures(&self, page: usize) -> bool {
        let Some(d) = self.session.get(self.id) else {
            return false;
        };
        // A document that keeps margins was written here: its text flows, pictures or not.
        if d.page_margins(page).is_some() {
            return false;
        }
        (page..self.pages.len().min(page + 2)).any(|p| !d.page_images(p).is_empty())
            || self.goes_on_to_a_laid_out_page(d, page)
    }

    /// Whether what overflows `page` would run on to a page that is laid out as a whole (or
    /// `page` is one). Each page that gets text moves as much on to the page after it, up to
    /// the first with room at its foot. A page is read once, until pages move: typing asks at
    /// each letter.
    fn goes_on_to_a_laid_out_page(&self, d: &pdfcraft_engine::Document, page: usize) -> bool {
        /// This many pages on, the text is taken to go on without end.
        const PAGES: usize = 8;
        /// A page whose content ends this much of its height above its foot has room.
        const ROOM: f64 = 0.25;
        for p in page..self.pages.len().min(page + PAGES) {
            let known = self.set.borrow().get(&p).copied();
            let (laid_out, room) = known.unwrap_or_else(|| {
                let laid_out = !d.page_images(p).is_empty() || d.page_is_laid_out(p);
                let height = self.pages[p].height_pt;
                let room = !laid_out && d.page_lowest(p).is_none_or(|low| low > height * ROOM);
                self.set.borrow_mut().insert(p, (laid_out, room));
                (laid_out, room)
            });
            if laid_out {
                return true;
            }
            if p > page && room {
                return false;
            }
        }
        false
    }

    /// Tells the engine to refuse the edit of `pages` about to be made where it would push text
    /// off a page whose text does not move on to the next: there it showed nowhere, in the
    /// saved file either.
    fn keep_text(&mut self, pages: impl Iterator<Item = usize>) {
        let kept = pages.filter(|p| self.laid_out_with_pictures(*p)).collect();
        self.session.keep_text_on(self.id, kept);
    }

    /// Text making room for a picture may not leave a page nothing moves on from: it would be
    /// gone past the page's foot. The engine refuses it then, and the picture stays in front.
    fn text_stays(&self, mut edit: Edit) -> Edit {
        match &mut edit {
            Edit::WrapText { page, leave, .. } => {
                *leave = *leave && !self.laid_out_with_pictures(*page);
            }
            Edit::Batch { edits, .. } => {
                for inner in edits {
                    *inner = self.text_stays(inner.clone());
                }
            }
            _ => {}
        }
        edit
    }

    /// Applies an edit; `map` says how it moves pages, if it does.
    fn apply(
        &mut self,
        edit: Edit,
        map: Option<PageMap>,
    ) -> Result<(), pdfcraft_engine::EditError> {
        let (rewritten, also) = (rewritten_page(&edit), also_rewritten(&edit));
        self.keep_text(rewritten.iter().chain(&also).copied());
        let edit = self.text_stays(edit);
        self.session.apply(self.id, edit)?;
        self.applied(rewritten, also, map);
        Ok(())
    }

    /// Keeps the history in step after the engine applied an edit that rewrote page `rewritten`
    /// (and the pages `also`) and moved pages as `map` says.
    fn applied(&mut self, rewritten: Option<usize>, also: Vec<usize>, map: Option<PageMap>) {
        self.epoch += 1;
        // Text changed or pages moved: each page's language is judged again.
        self.english.get_mut().clear();
        self.undo_reflow.push(self.reflow.clone());
        self.redo_reflow.clear();
        if let Some(map) = &map {
            self.set.get_mut().clear();
            // Pages moved: the text goes on making room on the pages where they are now. What it
            // goes back to is as it is now where the page has another number.
            let old = std::mem::take(&mut self.reflow);
            for (was, wrapped) in old {
                if let Some(now) = map.position_of(was) {
                    self.reflow.insert(now, wrapped);
                    if now != was {
                        self.rebase(now);
                    }
                }
            }
        }
        if let Some(page) = rewritten {
            self.rebase(page);
        }
        for page in also {
            self.rebase(page);
        }
        let fonts = self
            .session
            .get(self.id)
            .map(|d| fontnote::warnings(d.font_substitutes().into_iter().map(|n| n.substitute)))
            .unwrap_or_default();
        self.undo_fonts.push(fonts);
        self.redo_fonts.clear();
        self.last_cut = self.session.get(self.id).and_then(|d| d.cut_off());
        self.undo_maps.push(map);
        self.redo_maps.clear();
        self.undo_joined.push(false);
        self.redo_joined.clear();
        self.stale_redo = 0;
        // The steps that could have been redone are gone, with their carets.
        let depth = self.undo_maps.len();
        self.caret_log.retain(|c| c.depth < depth);
    }

    /// The last step belongs to the one before it: undo and redo take them together.
    fn join_last(&mut self) {
        if let Some(last) = self.undo_joined.last_mut() {
            *last = true;
        }
    }

    /// Applies `edit` in place of the last edit, a typed paragraph's previous draft: as `undo`
    /// and then `apply`, without the engine showing the page as it was in between. When the engine
    /// refuses `edit`, the last edit stays.
    fn replace_last(&mut self, edit: Edit) -> Result<(), pdfcraft_engine::EditError> {
        let rewritten = rewritten_page(&edit);
        self.keep_text(rewritten.iter().copied().chain(also_rewritten(&edit)));
        self.session.replace_last(self.id, edit)?;
        self.replaced(rewritten);
        Ok(())
    }

    /// Keeps the history in step after the engine put an edit that rewrote page `rewritten` in
    /// place of the last edit.
    fn replaced(&mut self, rewritten: Option<usize>) {
        self.epoch += 1;
        // Text changed or pages moved: each page's language is judged again.
        self.english.get_mut().clear();
        self.redo_reflow.clear();
        if let Some(page) = rewritten {
            self.rebase(page);
        }
        let fonts = self
            .session
            .get(self.id)
            .map(|d| fontnote::warnings(d.font_substitutes().into_iter().map(|n| n.substitute)))
            .unwrap_or_default();
        if let Some(last) = self.undo_fonts.last_mut() {
            *last = fonts;
        }
        self.redo_fonts.clear();
        self.last_cut = self.session.get(self.id).and_then(|d| d.cut_off());
        self.redo_maps.clear();
        self.stale_redo = 0;
    }

    /// Takes back the last edit. Gives how it moved pages, as the change from before it to
    /// after it, if it did.
    fn undo(&mut self) -> Result<Option<PageMap>, pdfcraft_engine::EditError> {
        self.session.undo(self.id)?;
        Ok(self.undone())
    }

    /// Keeps the history in step after the engine took back the last edit. Gives how it moved
    /// pages, as the change from before it to after it, if it did.
    fn undone(&mut self) -> Option<PageMap> {
        self.epoch += 1;
        self.last_cut = None;
        // Text changed or pages moved: each page's language is judged again.
        self.english.get_mut().clear();
        self.set.get_mut().clear();
        let map = self.undo_maps.pop().flatten();
        let joined = self.undo_joined.pop().unwrap_or(false);
        self.redo_joined.push(joined);
        let fonts = self.undo_fonts.pop().unwrap_or_default();
        self.redo_fonts.push(fonts);
        self.redo_maps.push(map.clone());
        let before = self.undo_reflow.pop().unwrap_or_default();
        self.redo_reflow
            .push(std::mem::replace(&mut self.reflow, before));
        map.map(|m| m.inverse())
    }

    /// `edit` (a typed paragraph) followed, on a page whose text makes room for pictures, by
    /// making room again where the paragraph grew under one: one step. Beside a picture the text
    /// flows around, the typed paragraph flows around it too. `None` elsewhere.
    fn with_room(&self, edit: &Edit) -> Option<Edit> {
        let (page, w, typed) = match edit {
            Edit::EditTextBlock {
                page,
                block,
                text,
                style,
            } => {
                let w = self.reflow.get(page)?;
                let typed = Edit::EditTextBlock {
                    page: *page,
                    block: *block,
                    text: text.clone(),
                    style: pdfcraft_engine::BlockStyle {
                        flow_around: w.beside.iter().copied().collect(),
                        ..style.clone()
                    },
                };
                (page, w, typed)
            }
            // A new text is written first, then flows as the page's other text does.
            Edit::CreateTextBlock { page, .. } => (page, self.reflow.get(page)?, edit.clone()),
            _ => return None,
        };
        Some(Edit::Batch {
            label: "Edit text".into(),
            edits: vec![
                typed,
                Edit::WrapText {
                    page: *page,
                    base: None,
                    around: w.around.iter().copied().collect(),
                    beside: w.beside.iter().copied().collect(),
                    leave: false,
                },
            ],
        })
    }

    /// Whether `edit` types into a page whose text flows around a picture (Wrap Text Around).
    fn flows(&self, edit: &Edit) -> bool {
        matches!(edit, Edit::EditTextBlock { page, .. } if self.reflow.get(page).is_some_and(|w| !w.beside.is_empty()))
    }

    /// A page whose text makes room for pictures was rewritten some other way (a paragraph typed
    /// into): the layout its text went back to holds no more. The room already made stays.
    fn rebase(&mut self, page: usize) {
        if let Some(w) = self.reflow.get_mut(&page) {
            w.base = TextBase::Around(w.pictures());
        }
    }

    /// Whether there is a step to redo that the user took back.
    fn can_redo(&self) -> bool {
        self.redo_maps.len() > self.stale_redo
            && self
                .session
                .get(self.id)
                .is_some_and(|d| d.can_redo().is_some())
    }

    /// The step just taken back is no step of the user's: it is not offered for redo.
    fn discard_redo(&mut self) {
        self.stale_redo = self.redo_maps.len();
    }

    fn redo(&mut self) -> Result<Option<PageMap>, pdfcraft_engine::EditError> {
        if !self.can_redo() {
            return Ok(None);
        }
        self.session.redo(self.id)?;
        self.epoch += 1;
        self.last_cut = None;
        // Text changed or pages moved: each page's language is judged again.
        self.english.get_mut().clear();
        self.set.get_mut().clear();
        let map = self.redo_maps.pop().flatten();
        let joined = self.redo_joined.pop().unwrap_or(false);
        self.undo_joined.push(joined);
        let fonts = self.redo_fonts.pop().unwrap_or_default();
        self.undo_fonts.push(fonts);
        self.undo_maps.push(map.clone());
        let after = self.redo_reflow.pop().unwrap_or_default();
        self.undo_reflow
            .push(std::mem::replace(&mut self.reflow, after));
        Ok(map)
    }

    /// The pages' sizes as the engine has them now, in points.
    fn engine_sizes(&self) -> Vec<(f64, f64)> {
        self.session
            .get(self.id)
            .map(|d| {
                d.info
                    .pages
                    .iter()
                    .map(|p| (f64::from(p.width), f64::from(p.height)))
                    .collect()
            })
            .unwrap_or_default()
    }
}

struct Page {
    /// Holds the size holder, the picture over it and, on the edited page, the cursor layer.
    overlay: gtk::Overlay,
    /// An empty box that gives the page its size on screen. The picture lies over it and does
    /// not count for the size, so a picture drawn at another zoom never makes the page bigger.
    sizer: gtk::Box,
    picture: gtk::Picture,
    /// See-through layer over the picture that draws the search's marks.
    marks: gtk::DrawingArea,
    /// Top edge and height in the scrolling view's column, in screen pixels.
    top: f64,
    height: f64,
    /// Size in points.
    width_pt: f64,
    height_pt: f64,
    /// The picture is drawn at the current scale.
    drawn: bool,
    /// The paragraphs' boxes in PDF user space, read when the pointer first moves over the
    /// page after a change.
    boxes: Option<Vec<[f64; 4]>>,
    /// The page's picture as far as it has come, while it is drawn in parts.
    parts: Option<Parts>,
}

/// A page's picture drawn in parts: the engine draws each part on a thread of its own, so a
/// page on screen is there several times sooner than drawn whole. The parts are rows across
/// the page (in columns too where the picture is wider than the engine's largest part).
struct Parts {
    /// What the parts are of: the scale and the document's state (`OpenDoc::epoch`).
    scale: f32,
    epoch: u64,
    width: u32,
    height: u32,
    tiles: Vec<Tile>,
    /// Which of `tiles` have come.
    got: Vec<bool>,
    /// The picture's pixels, filled in as the parts come (empty until the first one).
    words: Vec<u32>,
    error: Option<String>,
}

impl Parts {
    /// The parts of a picture `width` by `height` device pixels at `scale`, for `threads`
    /// threads drawing at once.
    fn new(scale: f32, epoch: u64, width: u32, height: u32, threads: u32) -> Self {
        let tiles = part_tiles(width, height, threads);
        Parts {
            scale,
            epoch,
            width,
            height,
            got: vec![false; tiles.len()],
            tiles,
            words: Vec::new(),
            error: None,
        }
    }

    /// Takes a part the engine drew. Gives the whole picture once every part has come.
    fn take(&mut self, result: RenderedPage) -> Option<RenderedPage> {
        let tile = result.request.tile?;
        let at = self.tiles.iter().position(|t| *t == tile)?;
        if self.got[at] {
            return None;
        }
        self.got[at] = true;
        if let Some(error) = result.error {
            self.error.get_or_insert(error);
        } else if result.width == tile.w && result.height == tile.h {
            if self.words.is_empty() {
                self.words = vec![0; self.width as usize * self.height as usize];
            }
            let (row, left) = (self.width as usize, tile.x as usize);
            let part = result.rgba.into_words();
            for (y, line) in part.chunks_exact(tile.w as usize).enumerate() {
                let start = (tile.y as usize + y) * row + left;
                if let Some(to) = self.words.get_mut(start..start + line.len()) {
                    to.copy_from_slice(line);
                }
            }
        } else {
            self.error
                .get_or_insert_with(|| "a part of the page came in the wrong size".to_owned());
        }
        if !self.got.iter().all(|g| *g) {
            return None;
        }
        let error = self.error.take();
        let words = std::mem::take(&mut self.words);
        Some(RenderedPage {
            request: RenderRequest {
                page: result.request.page,
                scale: self.scale,
                ..Default::default()
            },
            width: if error.is_some() { 0 } else { self.width },
            height: if error.is_some() { 0 } else { self.height },
            rgba: if error.is_some() {
                Default::default()
            } else {
                words.into()
            },
            error,
            text: None,
            warnings: result.warnings,
            millis: result.millis,
        })
    }
}

/// The parts a picture of `width` by `height` device pixels is drawn in by `threads` threads:
/// one row for each thread where the rows stay high enough, each row cut into columns where
/// the picture is wider than the engine's largest part.
fn part_tiles(width: u32, height: u32, threads: u32) -> Vec<Tile> {
    let columns = width.div_ceil(MAX_PART).max(1);
    let rows = threads
        .min(height / MIN_PART)
        .max(height.div_ceil(MAX_PART))
        .max(1);
    let (w, h) = (width.div_ceil(columns), height.div_ceil(rows));
    let mut tiles = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let (x, y) = (column * w, row * h);
            if x < width && y < height {
                tiles.push(Tile {
                    x,
                    y,
                    w: w.min(width - x),
                    h: h.min(height - y),
                });
            }
        }
    }
    tiles
}

/// How many threads the engine draws a document's pages with (its own rule: one less than the
/// processor's, between one and seven).
fn drawing_threads() -> u32 {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    cores.clamp(2, 8) as u32 - 1
}

/// Which picture of a page: one added with Add picture (counted among the page's added items,
/// as the engine does), or one that was in the file (counted among its images).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Added(usize),
    Existing(usize),
}

/// The drawn shape selected with Select Objects: a line or a box the page draws, which Delete
/// removes.
struct Drawing {
    page: usize,
    /// Its number among the page's drawn shapes, as the engine counts them.
    index: usize,
    /// Its box on the page as shown, in points, y down.
    rect: [f64; 4],
}

/// The picture selected, and the drag in progress on it.
struct Selected {
    page: usize,
    which: Which,
    /// Its box on the page as shown, in points, y down.
    rect: [f64; 4],
    /// Its box in the page's user space (what the engine moves an existing picture by).
    user: [f64; 4],
    drag: Option<Drag>,
}

/// The page count and, for some pages, the boxes (user space) of their pictures.
type PictureSnapshot = (usize, Vec<(usize, Vec<[f64; 4]>)>);

/// What a click can pick: the picture, and its box in user space.
type Pick = (Which, [f64; 4]);

/// A press on the selected picture: its body moves it, a corner resizes it.
struct Drag {
    corner: Option<Corner>,
    /// Where the press was, in points.
    start: (f64, f64),
    from: [f64; 4],
    /// The box it would have if the button were let go now, on its own page.
    now: [f64; 4],
    /// A moved picture (not a resized one) held over a page: that page and the box it would
    /// take there. It is the picture's own page while the pointer is on it, another page when
    /// the drop would move it there, and `None` over no page (the drop does nothing).
    over: Option<(usize, [f64; 4])>,
}

/// How far the pointer must be from a corner to take its handle, and how big a handle is
/// drawn, in screen pixels.
const HANDLE: f64 = 6.0;

/// Where drafts are sent to be worked out, with where to send each one's work back.
type JobSender = mpsc::Sender<(
    pdfcraft_engine::ContentJob,
    mpsc::Sender<pdfcraft_engine::ContentWork>,
)>;

/// A draft the engine works on in another thread.
struct Job {
    /// Where the work comes back (nothing comes if it failed unexpectedly).
    done: mpsc::Receiver<pdfcraft_engine::ContentWork>,
    /// The work, once it came back early (see `watch_job`).
    work: Option<pdfcraft_engine::ContentWork>,
    /// The edits tried, in order (see `try_in_turn`), and whether in place of the last edit.
    tries: Vec<Edit>,
    replace: bool,
    landed: Landed,
}

/// A newly placed text box (new blank document or Add Text Box tool): each draft of its text
/// makes it anew (`Edit::CreateTextBlock`).
#[derive(Clone, Copy)]
struct NewBox {
    /// Box bounds in view space (points, y down): `[x0, y0, x1, y1]`.
    rect_view: [f64; 4],
    family: FontFamily,
    size: f64,
    kind: BoxKind,
}

impl NewBox {
    /// Where the caret stands while the page shows nothing of the box: one row down for each
    /// line end in `before`, the text before the caret. Rows past the foot of a page's text area
    /// (the text typed there goes on to the next page) keep the caret on its last row.
    fn caret(&self, before: &str) -> [f64; 4] {
        let [x0, y0, _, y1] = self.rect_view;
        let down = before.matches(['\n', '\u{2028}']).count() as f64 * self.size * 1.2;
        let most = match self.kind {
            BoxKind::Page => (y1 - y0 - self.size * 1.2).max(0.0),
            BoxKind::Placed | BoxKind::Below => f64::INFINITY,
        };
        let top = y0 + down.min(most);
        [x0, top, x0, top + self.size]
    }
}

/// What a new text box is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoxKind {
    /// Placed by hand with Add Text Box: its outline shows until something is typed.
    Placed,
    /// The text area of a page with nothing on it: all that is typed on the page is in it, and
    /// nothing but the cursor shows.
    Page,
    /// A new paragraph under another one.
    Below,
}

/// Where the cursor was in text that may have moved since: the paragraph's page, about how far
/// down it was, its text and the cursor's place in that (see `spot_of`).
#[derive(Clone)]
struct TypedAt {
    page: usize,
    near_y: f64,
    text: String,
    cursor: usize,
}

/// A caret and the selection's other end in a paragraph's text, as bytes.
#[derive(Clone, Copy)]
struct Mark {
    cursor: usize,
    anchor: Option<usize>,
}

/// A typing step of the history, and where the caret was in its paragraph before it and after
/// it: undo and redo put the caret back there.
struct CaretStep {
    /// How many steps the history had once this one was in it.
    depth: usize,
    page: usize,
    block: usize,
    before: Mark,
    after: Mark,
    /// The paragraph the caret stood in after the step, when it is another one than before it
    /// (a paragraph split in two or joined to the one above): its page and number.
    after_in: Option<(usize, usize)>,
}

/// A typing step's paragraph (page, number), the caret before and after it, and the paragraph
/// the caret is in after it when that is another one (see `CaretStep`).
type TypingStep = (usize, usize, Mark, Mark, Option<(usize, usize)>);

/// What a draft given to the engine becomes once the engine takes it.
struct Landed {
    /// The draft is the visit's first of a new undo step (it is not in place of the last one).
    new_step: bool,
    /// The text, formatting ranges, and paragraph style the engine then holds.
    target: AppliedDraft,
    /// The draft (with its cursor) as it was given.
    draft: Draft,
    /// The draft is the paragraph as the page had it: the visit's edit is taken back.
    untouched: bool,
}

type AppliedDraft = (String, Vec<StyleRange>, ParagraphFormat);

/// Where typing into a paragraph began, to be gone back to when the text is typed back to what
/// it was: moving what overflows on to the next page (or filling room from it) is not an exact
/// undo of itself, so the typing, and the moves it caused, are taken back instead.
#[derive(Clone)]
struct Home {
    /// How many steps the history had.
    depth: usize,
    /// What the document's `epoch` was after the latest change of this typing or the moves it
    /// caused: any other change since ends the way back.
    epoch: u64,
    /// The paragraph's text, with no change of looks, and where it was on the page.
    text: String,
    page: usize,
    block: usize,
}

struct Editing {
    page: usize,
    /// The paragraph's number among the page's paragraphs before this visit's edit.
    block: usize,
    /// Present when typing into a freshly created text box (New Document or Add Text Box).
    new_box: Option<NewBox>,
    /// Explicit box width (in points) for wrapping a newly created text box.
    box_width: Option<f64>,
    /// Empty rows at the end of the draft whose room the page already has: typed in the visit
    /// before the pages moved, and typed again at the start of this one (see
    /// `flow_keeping_cursor`).
    rows_made: usize,
    /// Line ends at the start of the draft whose rows the page already has: sent with an earlier
    /// step of this visit (Enter with the caret before the paragraph's first letter), they are
    /// empty rows of the paragraph above it now, and are not made a second time.
    lead_made: usize,
    /// The paragraph's text when the visit started.
    original: String,
    draft: Draft,
    /// Where the cursor was after the last change of the text: as long as it is still there,
    /// the word at it is being written.
    writing: Option<usize>,
    /// The draft the engine last accepted, and with it the cursor.
    good: Draft,
    /// The text and formatting the engine holds for this visit (one undo step), if any.
    applied: Option<AppliedDraft>,
    /// The next draft starts a new undo step, though the visit's earlier typing is in the
    /// engine already (see `seal_step`).
    fresh: bool,
    /// Set where a step was to end but the next draft takes the place of this one all the same
    /// (see `seal_step`): the document's `epoch` then. After any other change of the document
    /// the next draft is a step of its own.
    unsealed: Option<u64>,
    /// Where the caret and selection were when the step being typed began.
    step_from: Option<Mark>,
    /// How far Indent and Outdent have moved the paragraph, in points: in this visit, and before
    /// it as far as the engine remembers.
    held: f64,
    /// Where the paragraph's left edge belongs while it is centred or set to the right: it goes
    /// back there when it is set to the left or justified again.
    left_edge: Option<f64>,
    /// The lines typed after the paragraph's text are paragraphs of their own, though the page
    /// already had a line end at the paragraph's end: the line typed on its empty row that hangs.
    lines_apart: bool,
    /// How many letters the paragraph had when a pause in typing last tried to fill the page
    /// from the next one (see `pull_on_pause`): tried again only once it is shorter.
    pull_tried: Option<usize>,
    /// Where this typing began (see `Home`).
    home: Option<Home>,
    /// Edits that are part of this visit's step and come before the paragraph's own: the
    /// paragraphs emptied when the visit started by removing text selected across paragraphs.
    /// `block` counts the paragraphs as they are after these.
    before: Vec<Edit>,
    /// Where the draft's letters are on the page, from the latest text layer.
    placement: Option<Placement>,
    /// The page's letters, from the same text layer.
    letters: Vec<Letter>,
    /// Roughly where the paragraph starts on the page, in points: picks between repeats.
    near_y: f64,
    /// A text layer of the page is needed (the page changed or editing just started).
    text_wanted: bool,
    /// A click to turn into a cursor position once the text layer is there, in points, and
    /// click count (1 = caret, 2 = word, 3 = paragraph).
    click: Option<(f64, f64, i32)>,
    /// The family of the paragraph's font, for letters the preview draws itself.
    family: String,
    /// The latest text layer (`placement`) is of the draft the engine holds (`good`).
    text_current: bool,
    /// The page's picture on screen is of the draft the engine holds.
    picture_current: bool,
    /// A picture of the draft the engine holds that waits for its text layer: the two are put
    /// on screen together, so the preview of newer drafts always knows its letters.
    waiting: Option<RenderedPage>,
    /// The page's picture on screen, what it shows and where its letters are: the preview of a
    /// newer draft is drawn from it (see `draw_preview`).
    shown: Option<Shown>,
    /// Where the cursor was drawn last (page points): drawn again while the picture on screen
    /// is the one of an edit that has been replaced (see `Shown::frozen`).
    last_caret: Cell<Option<[f64; 4]>>,
    /// Where the paragraph's left edge was (page points) when the undo step being typed
    /// began: each draft of the step replaces the last one, so the engine lays it out from
    /// the paragraph as it was then.
    step_left: Cell<Option<f64>>,
    /// Until when the next draft waits for the picture of the draft the engine holds: putting
    /// the next one in place makes the engine start the page's picture afresh, so drafts typed
    /// faster than pictures are drawn would otherwise leave the page without a new picture
    /// until the typing stops. `None` once that picture is on screen.
    picture_due: Option<Instant>,
}

impl Editing {
    /// The draft's text before the cursor.
    fn before_cursor(&self) -> &str {
        let text = &self.draft.text;
        &text[..text.floor_char_boundary(self.draft.cursor.min(text.len()))]
    }

    /// Where the cursor belongs on the page's picture on screen (page points): by the draft
    /// when the picture shows it, else where the cursor was drawn last.
    fn picture_caret(&self) -> Option<[f64; 4]> {
        let current = self.shown.as_ref().is_some_and(|s| {
            !s.frozen && s.draft.same_content(&self.draft) && !s.draft.breaks_differ(&self.draft)
        });
        current
            .then(|| self.placement.as_ref().and_then(|p| p.caret(&self.draft)))
            .flatten()
            .or(self.last_caret.get())
    }

    /// What is typed next is an undo step of its own, made of the page as the engine has it now.
    fn start_step(&mut self, doc: &OpenDoc) {
        self.unsealed = None;
        self.step_from = None;
        self.fresh = true;
        self.before.clear();
        if let Some((text, ..)) = &self.applied {
            // A line end typed into the paragraph can make the page read it as several (each
            // row of a table cell's paragraph ends short of the cell's edge): the paragraph's
            // number is then only its first. What is typed next stands in place of all of
            // them: those after it are emptied first, in the same step. Typed into the first
            // alone, the next key wrote the rest of the text a second time over them.
            let more = doc.split_into(self.page, self.block, text);
            self.before = (self.block + 1..=self.block + more)
                .rev()
                .map(|block| Edit::EditTextBlock {
                    page: self.page,
                    block,
                    text: String::new(),
                    style: block_style(&[], ParagraphFormat::default(), None),
                })
                .collect();
            // Line ends typed at the paragraph's end made their room in the page already:
            // what is sent next makes it no second time, and takes it back with them.
            self.rows_made = end_rows(text).saturating_sub(end_rows(&self.original));
            // So did line ends typed before its first letter: the page has them as empty
            // rows of the paragraph above, and the next Enter there makes only its own.
            self.lead_made = lead_rows(text).saturating_sub(lead_rows(&self.original));
        }
        self.rebase_on_engine();
    }

    /// Once a step is sealed, the engine's paragraph looks as the draft does: what is typed
    /// next is given only the looks that differ from that (a letter typed after a bold one
    /// takes its run, so a plain letter there must be asked for as plain).
    fn rebase_on_engine(&mut self) {
        self.draft.rebase_looks();
        self.good.rebase_looks();
        self.draft.rebase_paragraph();
        self.good.rebase_paragraph();
        let ranges = self.draft.ranges();
        if let Some(applied) = self.applied.as_mut() {
            applied.1 = ranges;
            applied.2.align = self.draft.align;
            applied.2.indent = self.draft.indent;
        }
    }

    /// Whether the lines of `text`, its draft, are paragraphs of their own: in a text box being
    /// made, and once a line end was typed into a paragraph. (The lines a paragraph of the page
    /// came with, as in an address, stay one paragraph.) The empty rows a paragraph ends with were
    /// typed with Enter, so a line typed on one of them is a paragraph of its own too, also when
    /// the Enter was pressed in an earlier visit (a paragraph typed under a heading after the
    /// heading was made bold was one block with it).
    fn paragraphs(&self, text: &str) -> bool {
        let lines = |t: &str| t.matches('\n').count();
        lines(text) > 0
            && (self.new_box.is_some()
                || self.lines_apart
                || lines(text) > lines(self.original.trim_end_matches('\n')))
    }
}

/// A paragraph to start typing into that is not as the page first had it (see `edit_block_at`).
struct Visit {
    /// Its text before the edit that the visit starts with.
    original: String,
    /// Its text and looks now.
    draft: Draft,
    family: String,
    /// Its top on the page, in points.
    top: f64,
}

/// A caret's place: page, paragraph, byte in it.
type CaretPlace = (usize, usize, usize);

/// Moves the draft's cursor one step; `placement` says where its rows are on the page.
///
/// For Up and Down it says what the step did (see `Placement::vertical`); `goal` is the x a run
/// of presses aims for.
fn step_draft(
    d: &mut Draft,
    placement: Option<&Placement>,
    step: Move,
    goal: Option<f64>,
) -> Option<Vertical> {
    // Home, End, Up and Down know where the cursor stands on a split word; the others lose it.
    if matches!(step, Move::Left | Move::Right) || placement.is_none() {
        d.row_start = None;
    }
    match (step, placement) {
        (Move::Left, _) => d.left(),
        (Move::Right, _) => d.right(),
        (Move::Up, Some(p)) => return Some(p.vertical(d, -1, goal)),
        (Move::Down, Some(p)) => return Some(p.vertical(d, 1, goal)),
        (Move::Up, None) => {
            d.cursor = 0;
            return Some(Vertical::unplaced(goal));
        }
        (Move::Down, None) => {
            d.cursor = d.text.len();
            return Some(Vertical::unplaced(goal));
        }
        (Move::Home, Some(p)) => p.line_edge(d, false),
        (Move::End, Some(p)) => p.line_edge(d, true),
        (Move::Home, None) => d.cursor = 0,
        (Move::End, None) => d.cursor = d.text.len(),
    }
    None
}

/// The picture of an edit that ended, kept for the paragraph opened next: when it ended, its
/// page, the picture, and where the cursor stood on it.
type KeptPicture = (Instant, usize, Shown, Option<[f64; 4]>);

/// A picture of the edited page on screen, with the draft it shows and its letters.
struct Shown {
    draft: Draft,
    placement: Placement,
    texture: gdk::Texture,
    /// The picture is the one of an edit that was replaced (paragraphs joined or split, a line
    /// break taken out): it stays, with its spelling marks and the cursor, until the engine's
    /// new picture comes, but the newer draft is not previewed from it.
    frozen: bool,
    /// The texture's pixels for drawing with cairo, made the first time they are needed.
    surface: std::cell::OnceCell<Option<gtk::cairo::ImageSurface>>,
}

impl Shown {
    fn surface(&self) -> Option<&gtk::cairo::ImageSurface> {
        self.surface
            .get_or_init(|| {
                let mut downloader = gdk::TextureDownloader::new(&self.texture);
                // Cairo's ARGB32 is premultiplied BGRA in memory on little-endian machines.
                let format = if cfg!(target_endian = "little") {
                    gdk::MemoryFormat::B8g8r8a8Premultiplied
                } else {
                    gdk::MemoryFormat::A8r8g8b8Premultiplied
                };
                downloader.set_format(format);
                let (bytes, stride) = downloader.download_bytes();
                gtk::cairo::ImageSurface::create_for_data(
                    bytes.to_vec(),
                    gtk::cairo::Format::ARgb32,
                    self.texture.width(),
                    self.texture.height(),
                    i32::try_from(stride).ok()?,
                )
                .ok()
            })
            .as_ref()
    }
}

/// The colour of `surface`'s pixel at (x, y) (in its pixels), as RGB from 0 to 255.
fn pixel_of(surface: &gtk::cairo::ImageSurface, x: f64, y: f64) -> Option<[u8; 3]> {
    let mut one = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 1, 1).ok()?;
    {
        let cr = gtk::cairo::Context::new(&one).ok()?;
        cr.set_source_surface(surface, -x.floor(), -y.floor())
            .ok()?;
        cr.paint().ok()?;
    }
    let data = one.data().ok()?;
    // Premultiplied BGRA in memory on little-endian machines; the page has no transparency.
    let px: [u8; 4] = data.get(..4)?.try_into().ok()?;
    Some(if cfg!(target_endian = "little") {
        [px[2], px[1], px[0]]
    } else {
        [px[1], px[2], px[3]]
    })
}

/// How long the same message is not reported again: see [`PageView::report`].
const REPORT_QUIET: Duration = Duration::from_secs(10);

/// How far the pointer goes with the button held, in pixels, before it is a drag.
const DRAG_STARTS: f64 = 3.0;

/// The engine's messages are written for programmers: they name its build settings, its fonts and
/// the buttons of another program. A person who knows Word reads these instead (the engine's own
/// words still go to the log). A message Redsnout Editor wrote itself is shown as it is, starting with a
/// capital letter.
fn in_plain_words(message: &str) -> String {
    const STAND_IN: &str = "Choose a stand-in font in More Formatting.";
    // A letter no font can draw: "… has no glyph for x (U+0078) …" or "… for U+0078 …".
    if let Some((_, rest)) = message.split_once("has no glyph for ") {
        let letter = match rest.strip_prefix("U+") {
            Some(hex) => {
                let digits: String = hex.chars().take_while(char::is_ascii_hexdigit).collect();
                u32::from_str_radix(&digits, 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            None => rest
                .split_once(" (U+")
                .and_then(|(letter, _)| letter.chars().next()),
        };
        return match letter.filter(|c| shows_as_itself(*c)) {
            Some(letter) => format!("No font found for “{letter}”. {STAND_IN}"),
            None => format!("No font found for a symbol in this text. {STAND_IN}"),
        };
    }
    // A script the build has no font for: "this text needs PdfCraft's Hebrew fallback font …",
    // "Arabic text needs PdfCraft's Arabic font, which this build doesn't include …".
    if message.contains("this build doesn't include") || message.contains("CRAFT_FONTS_DIR") {
        let script = message
            .split_once("PdfCraft's ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .filter(|w| {
                w.chars().all(char::is_alphabetic)
                    && w.chars().next().is_some_and(char::is_uppercase)
            });
        return match script {
            Some(script) => {
                format!("This text can't be typed here: Redsnout Editor has no font for {script} letters.")
            }
            None => "This text can't be typed here: Redsnout Editor has no font for some of its letters."
                .to_owned(),
        };
    }
    // A font in the file too incomplete to type joined letters (Arabic) with: "complex text in
    // Jeezah needs its complete source TrueType/OpenType font; use Load font to keep it". The
    // testers found no "Load font": it is the last row of the font menu.
    if message.contains("needs its complete source TrueType/OpenType font") {
        let font = message
            .split_once("complex text in ")
            .and_then(|(_, rest)| rest.split_once(" needs"))
            .map(|(font, _)| font.trim())
            .filter(|font| !font.is_empty());
        let font = font.map_or_else(|| "The font".to_owned(), |f| format!("“{f}”"));
        return format!(
            "{font} is not whole in this file. To type here, choose Load Font in the font menu \
             and pick its .ttf or .otf file."
        );
    }
    // The rewritten paragraph would not read as typed.
    if message.contains("would not show the paragraph's text as typed") {
        return "This change can't be made here: some letters would be lost or fall off the page."
            .to_owned();
    }
    // The text can't move out from under a picture ("Move Text Below", "Wrap Text").
    if message.contains("reaches across where the text would part") {
        return "The text can't move out from under this picture: another picture beside the \
                text is in the way."
            .to_owned();
    }
    if message.contains("runs through the text the picture covers") {
        return "The text can't move out from under this picture: a box or the lines of a table \
                run through it."
            .to_owned();
    }
    if let Some(why) = message.strip_prefix("the edit was not applied: ") {
        return format!("This change can't be made here. {}", in_plain_words(why));
    }
    capitalized(message)
}

/// Whether `c` shows as a letter or sign of its own when put in a sentence: not a control
/// character, and not one of the private-use codes a symbol font draws pictures with.
fn shows_as_itself(c: char) -> bool {
    let code = u32::from(c);
    !c.is_control()
        && !c.is_whitespace()
        && !(0xE000..=0xF8FF).contains(&code)
        && !(0xF0000..=0x10FFFF).contains(&code)
}

/// `text` with its first letter a capital.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Where the `count` files of a split document go in `folder`: `stem-1.pdf`, `stem-2.pdf`, …
/// If one of those names is `taken`, all the files are named after `stem (2)` instead, or the
/// next number that is free.
fn part_paths(
    folder: &Path,
    stem: &str,
    count: usize,
    taken: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut tried = 1;
    loop {
        let base = match tried {
            1 => stem.to_owned(),
            n => format!("{stem} ({n})"),
        };
        let paths: Vec<PathBuf> = (1..=count)
            .map(|part| folder.join(format!("{base}-{part}.pdf")))
            .collect();
        if !paths.iter().any(|p| taken(p)) {
            return paths;
        }
        tried += 1;
    }
}

/// How the engine's reason why a match was not replaced is said in the window.
pub(crate) fn skip_in_plain_words(skip: pdfcraft_engine::find_replace::Skip) -> &'static str {
    use pdfcraft_engine::find_replace::Skip;
    match skip {
        Skip::SpansParagraphs => "it runs across two paragraphs",
        Skip::ScannedText => "it is on a scanned page",
        Skip::MissingGlyphs => "the text's font has no letters for the new words",
        Skip::Refused => "its paragraph can't be changed here",
        Skip::NotEditable => "its text can't be edited",
    }
}

/// What Replace All says it did: how many matches it replaced, and for those it left, how many
/// and why, in plain words. "Replaced 8 occurrences (5 skipped)" gave no reason.
pub(crate) fn replace_all_summary(
    replaced: usize,
    skipped: &std::collections::BTreeMap<pdfcraft_engine::find_replace::Skip, usize>,
) -> String {
    use pdfcraft_engine::find_replace::Skip;
    let left: usize = skipped.values().sum();
    let reasons: Vec<String> = skipped
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(why, &n)| {
            let one = n == 1;
            let what = match why {
                Skip::SpansParagraphs => "running across two paragraphs",
                Skip::ScannedText if one => "on a scanned page",
                Skip::ScannedText => "on scanned pages",
                Skip::MissingGlyphs => "that the text's font has no letters for",
                Skip::Refused if one => "in a paragraph that can't be changed here",
                Skip::Refused => "in paragraphs that can't be changed here",
                Skip::NotEditable => "in text that can't be edited, such as a form field",
            };
            format!("{n} {what}")
        })
        .collect();
    let list = match reasons.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    };
    let total = replaced + left;
    match (replaced, left) {
        (0, 0) => "No matches found to replace".to_owned(),
        (1, 0) => "Replaced 1 match".to_owned(),
        (n, 0) => format!("Replaced {n} matches"),
        (0, _) => format!("No matches replaced. Left as they are: {list}"),
        (n, _) => format!("Replaced {n} of {total} matches. Left as they are: {list}"),
    }
}

impl PageView {
    pub fn new() -> Rc<Self> {
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(GAP)
            .margin_top(GAP)
            .margin_bottom(GAP)
            .margin_start(GAP)
            .margin_end(GAP)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .build();
        let scroller = gtk::ScrolledWindow::builder().child(&column).build();
        // Clicking into a paragraph focuses its page; the view must not jump to the page's top.
        if let Some(viewport) = scroller.child().and_downcast::<gtk::Viewport>() {
            viewport.set_scroll_to_focus(false);
            // It takes the keys when nothing on the pages does (see `focus_pages`).
            viewport.set_focusable(true);
        }
        let error = adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .build();
        let spinner = adw::Spinner::builder()
            .width_request(48)
            .height_request(48)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        spinner
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label("Opening")]);
        let page_spinner = adw::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .build();
        page_spinner
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label("Drawing the page")]);
        // On the white page a spinner in the dark style's light colour would not show: it sits
        // on the dark, see-through background of on-screen controls.
        let page_spinner_box = gtk::Box::builder()
            .css_classes(["osd", "page-spinner"])
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .visible(false)
            .build();
        page_spinner_box.append(&page_spinner);
        let stack = gtk::Stack::new();
        stack.add_named(&adw::Bin::new(), Some("empty"));
        let rulers = rulers::Rulers::new();
        let pages_area = gtk::Overlay::builder()
            .child(&rulers.around(&scroller))
            .build();
        pages_area.add_overlay(&page_spinner_box);
        stack.add_named(&pages_area, Some("pages"));
        stack.add_named(&error, Some("error"));
        stack.add_named(&spinner, Some("loading"));
        let cursor_layer = gtk::DrawingArea::builder().focusable(true).build();

        let view = Rc::new_cyclic(|me| Self {
            stack,
            scroller,
            rulers,
            column,
            rows: RefCell::new(Vec::new()),
            error,
            spinner,
            page_spinner: page_spinner_box,
            page_spinner_due: Cell::new(false),
            doc: RefCell::new(None),
            mode: Cell::new(ViewMode::Scroll),
            // 100 %: the pages look as they did before there was a zoom.
            zoom: Cell::new(Zoom::Manual(1.0)),
            factor: Cell::new(1.0),
            bottom_inset: Cell::new(0),
            current: Cell::new(0),
            jump: Cell::new(None),
            layout_queued: Cell::new(false),
            told: Cell::new(None),
            edit: RefCell::new(None),
            picture: RefCell::new(None),
            drawing: RefCell::new(None),
            span: RefCell::new(None),
            next_body: Cell::new(None),
            list_step: Cell::new(None),
            span_wanted: Cell::new(None),
            goal_x: Cell::new(None),
            goal_wait: Cell::new(None),
            held_steps: RefCell::new(Vec::new()),
            split_mark: Cell::new(None),
            owed_break: Cell::new(None),
            span_gen: Cell::new(0),
            text_probe: Cell::new(None),
            span_drag: Cell::new(false),
            blank_press: Cell::new(None),
            typed_at: RefCell::new(None),
            pull_due: Cell::new(None),
            push_due: Cell::new(None),
            page_foot: RefCell::new(Default::default()),
            pull_after: Cell::new(None),
            drag_pointer: Cell::new(None),
            drag_scroll: RefCell::new(None),
            cursor_layer,
            im: gtk::IMMulticontext::new(),
            cursor_light: Cell::new(1.0),
            blink_start: Cell::new(Instant::now()),
            beside: Cell::new(false),
            new_text: Cell::new((FontFamily::Helvetica, 12.0)),
            blink: RefCell::new(None),
            blink_rests: Cell::new(false),
            pull_pause: RefCell::new(None),
            apply_queued: Cell::new(false),
            job: RefCell::new(None),
            worker: RefCell::new(None),
            pumping: Cell::new(false),
            on_change: RefCell::new(None),
            on_view_change: RefCell::new(Vec::new()),
            on_error: RefCell::new(None),
            last_report: RefCell::new(None),
            search: RefCell::new(None),
            search_started: Cell::new(None),
            search_told: Cell::new(None),
            on_search_change: RefCell::new(None),
            reveal: Cell::new(None),
            thumbs: RefCell::new(Vec::new()),
            on_thumbnail: RefCell::new(Vec::new()),
            on_page_changed: RefCell::new(Vec::new()),
            on_pages_changed: RefCell::new(Vec::new()),
            on_drive_organize: RefCell::new(None),
            rich_clip: RefCell::new(None),
            picture_clip: RefCell::new(None),
            pushed_by_picture: RefCell::new(Default::default()),
            pushed_text: RefCell::new(Default::default()),
            spellcheck_enabled: Cell::new(true),
            kept_picture: RefCell::new(None),
            reopening: Cell::new(false),
            add_text_mode: Cell::new(false),
            shape_tool: Cell::new(None),
            shape_drag: Cell::new(None),
            shape_style: Cell::new(shapes::ShapeStyle::default()),
            copied: RefCell::new(None),
            painting: Cell::new(false),
            link_due: RefCell::new(None),
            objects: objects::Objects::default(),
            outside: RefCell::new(None),
            text_box_drag: Cell::new(None),
            context_menu: RefCell::new(None),
            hand_zoom: Default::default(),
            me: me.clone(),
        });
        // Warm up the background spell-check dictionary lazily.
        let _ = SpellChecker::global();

        // Ctrl+V on the pages without a caret (Ctrl+A is the reader's, see `window.rs`).
        let view_keys = gtk::EventControllerKey::new();
        let me = view.me.clone();
        view_keys.connect_key_pressed(move |_, key, _, mods| {
            let control = mods.contains(gdk::ModifierType::CONTROL_MASK)
                && !mods.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK);
            // Without a caret Ctrl+Home and Ctrl+End go to the first and the last page, as in
            // a word processor (with one, they take the caret there: see `key`).
            if control
                && matches!(
                    key,
                    gdk::Key::Home | gdk::Key::KP_Home | gdk::Key::End | gdk::Key::KP_End
                )
                && let Some(v) = me.upgrade()
                && v.has_document()
                && v.edit.borrow().is_none()
                && v.span.borrow().is_none()
            {
                let end = matches!(key, gdk::Key::End | gdk::Key::KP_End);
                v.go_to_page(if end {
                    v.page_count().saturating_sub(1)
                } else {
                    0
                });
                return glib::Propagation::Stop;
            }
            // Nothing selected (a picture was just cut): a picture on the clipboard goes on the
            // page in view.
            if control
                && key.to_lower() == gdk::Key::v
                && let Some(v) = me.upgrade()
                && v.has_document()
                && v.edit.borrow().is_none()
                && v.paste_picture(&v.scroller.clipboard())
            {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        view.scroller.add_controller(view_keys);
        // Ctrl and the wheel, the touchpad or two fingers change the size of the pages.
        view.set_up_hand_zoom();
        view.set_up_rulers();

        let adjustment = view.scroller.vadjustment();
        let me = view.me.clone();
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(v) = me.upgrade() {
                // Scrolled some other way than by going to a page: the position decides the
                // current page again.
                if let Some((_, value)) = v.jump.get()
                    && (adjustment.value() - value).abs() > 0.5
                {
                    v.jump.set(None);
                }
                v.request_pages();
                v.tell_view();
            }
        });
        // The window's size changed: a "fit" zoom follows it.
        for (adjustment, horizontal) in [
            (view.scroller.vadjustment(), false),
            (view.scroller.hadjustment(), true),
        ] {
            let me = view.me.clone();
            adjustment.connect_notify_local(Some("page-size"), move |_, _| {
                if let Some(v) = me.upgrade() {
                    // The scrolling view's rows are as wide as the window (see `layout`).
                    if !matches!(v.zoom.get(), Zoom::Manual(_))
                        || (horizontal && v.mode.get() == ViewMode::Scroll)
                    {
                        v.queue_layout();
                    }
                    v.request_pages();
                }
            });
            // The pages' new sizes reached the scroll bars: a match being gone to can now be
            // put in sight.
            let me = view.me.clone();
            adjustment.connect_changed(move |_| {
                if let Some(v) = me.upgrade() {
                    v.apply_reveal();
                }
            });
        }
        let me = view.me.clone();
        view.scroller
            .connect_notify_local(Some("scale-factor"), move |_, _| {
                if let Some(v) = me.upgrade() {
                    v.request_pages();
                }
            });
        view.set_up_typing();
        view
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.stack.upcast_ref()
    }

    pub fn connect_change(&self, f: impl Fn() + 'static) {
        self.on_change.replace(Some(Box::new(f)));
    }

    /// `f` shows a notice; with `true`, with an Undo button.
    pub fn connect_error(&self, f: impl Fn(&str, bool) + 'static) {
        self.on_error.replace(Some(Box::new(f)));
    }

    /// Keeps `pixels` free below the last page, and below a page that fits the window, so a
    /// bar floating over the bottom of the view hides no page. Set once, before a document
    /// is opened.
    pub fn set_bottom_inset(&self, pixels: i32) {
        self.bottom_inset.set(pixels);
        self.column.set_margin_bottom(GAP + pixels);
        self.layout();
    }

    /// Calls `f` whenever the current page, the page count, the view or the zoom changes.
    /// Any number of callbacks can be added; each is called.
    pub fn connect_view_change(&self, f: impl Fn() + 'static) {
        self.on_view_change.borrow_mut().push(Box::new(f));
    }

    /// Tells the view-change callback, if what it shows has changed since it was last told.
    fn tell_view(&self) {
        let now = (
            self.current_page(),
            self.page_count(),
            self.mode.get(),
            self.is_zoom_fit(),
            self.factor.get(),
        );
        if self.told.replace(Some(now)) == Some(now) {
            return;
        }
        for f in self.on_view_change.borrow().iter() {
            f();
        }
    }

    fn changed(&self) {
        let _t = trace::timed("changed (the window's buttons follow)");
        if let Some(f) = self.on_change.borrow().as_ref() {
            f();
        }
        self.tell_cut_off();
    }

    /// Writes `message` to the log and shows it in plain words. The same message again within
    /// [`REPORT_QUIET`] of the last time is neither: a refusal met by every key typed was
    /// logged, and shown, once per key.
    fn report(&self, message: &str) {
        let now = Instant::now();
        let again = self
            .last_report
            .replace(Some((message.to_owned(), now)))
            .is_some_and(|(last, at)| last == message && now.duration_since(at) < REPORT_QUIET);
        if again {
            return;
        }
        eprintln!("redsnout-editor: {message}");
        if let Some(f) = self.on_error.borrow().as_ref() {
            f(&in_plain_words(message), false);
        }
    }

    /// Shows a short notice (a toast) in the window.
    pub fn notify(&self, message: &str) {
        if let Some(f) = self.on_error.borrow().as_ref() {
            f(message, false);
        }
    }

    /// A notice with an Undo button.
    fn notify_undoable(&self, message: &str) {
        if let Some(f) = self.on_error.borrow().as_ref() {
            f(message, true);
        }
    }

    /// Shows the error icon; the message is its hover label.
    pub fn show_error(&self, message: &str) {
        eprintln!("redsnout-editor: {message}");
        self.stop_editing();
        self.clear_picture();
        self.release_document();
        self.error.set_tooltip_text(Some(message));
        self.error
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(message)]);
        self.stack.set_visible_child_name("error");
        self.changed();
        self.tell_view();
    }

    /// The widgets of page `index`, `width` by `height` points.
    fn make_page(&self, index: usize, width: f64, height: f64) -> Page {
        let picture = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Fill)
            .css_classes(["page"])
            .build();
        let sizer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let overlay = gtk::Overlay::builder()
            .child(&sizer)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .build();
        overlay.add_overlay(&picture);
        let marks = gtk::DrawingArea::builder().can_target(false).build();
        let me = self.me.clone();
        let width_pt = width;
        marks.set_draw_func(move |area, cr, _, _| {
            if let Some(view) = me.upgrade() {
                view.draw_marks(index, width_pt, area, cr);
            }
        });
        overlay.add_overlay(&marks);
        let click = gtk::GestureClick::new();
        // A finger on a touch screen that may yet move the page: the press waits for the
        // finger to lift without moving, and is a tap then (see `touch_moves_page`).
        let tap_due = Rc::new(Cell::new(false));
        let me = self.me.clone();
        let due = tap_due.clone();
        click.connect_pressed(move |gesture, presses, x, y| {
            if (1..=3).contains(&presses)
                && let Some(view) = me.upgrade()
            {
                let touch = gesture
                    .current_event_device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
                if touch && view.touch_moves_page(index, x, y) {
                    // Not claimed: once the finger moves, the scrolling area takes it.
                    due.set(true);
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let mods = gesture.current_event_state();
                // With the object tool, Control picks one more just as Shift does.
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK)
                    || (view.object_mode() && mods.contains(gdk::ModifierType::CONTROL_MASK));
                if presses == 1
                    && view.press_link(index, x, y, mods.contains(gdk::ModifierType::CONTROL_MASK))
                {
                    return;
                }
                view.click(index, x, y, presses, shift);
            }
        });
        let me = self.me.clone();
        let due = tap_due.clone();
        click.connect_released(move |gesture, presses, x, y| {
            if due.replace(false)
                && let Some(view) = me.upgrade()
                && !view.touch_pinched()
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if presses == 1 && view.press_link(index, x, y, false) {
                    view.follow_pressed_link();
                    return;
                }
                view.click(index, x, y, presses, false);
            }
        });
        // The finger moved: the page was moved, there is no tap.
        let due = tap_due.clone();
        click.connect_cancel(move |_, _| due.set(false));
        let due = tap_due.clone();
        click.connect_stopped(move |_| due.set(false));
        // Right-click opens the page context menu.
        let right_click = gtk::GestureClick::builder().button(3).build();
        let me = self.me.clone();
        right_click.connect_pressed(move |gesture, _, x, y| {
            if let Some(view) = me.upgrade() {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                view.open_context_menu(index, x, y);
            }
        });
        // Dragging selects: grouped with the click, so both see the same press.
        let drag = gtk::GestureDrag::new();
        drag.group_with(&click);
        let me = self.me.clone();
        // Until the pointer has gone a little way it is a click with an unsteady hand: taken as a
        // drag, it would cut the word a double click selected off at the pointer.
        let under_way = Rc::new(Cell::new(false));
        let begun = under_way.clone();
        drag.connect_drag_begin(move |_, _, _| begun.set(false));
        drag.connect_drag_update(move |gesture, dx, dy| {
            // A finger that moves the page selects nothing.
            if tap_due.get() {
                return;
            }
            if !under_way.get() && dx.hypot(dy) < DRAG_STARTS {
                return;
            }
            under_way.set(true);
            if let (Some(view), Some((x, y))) = (me.upgrade(), gesture.start_point()) {
                // A press that moves is a drag, not a click on a link.
                view.link_due.take();
                let shift = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                view.drag(index, x + dx, y + dy, shift);
            }
        });
        let me = self.me.clone();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(view) = me.upgrade() {
                view.finish_picture_drag(index);
                view.follow_pressed_link();
                view.paint_if_selected();
            }
        });
        overlay.add_controller(click);
        overlay.add_controller(right_click);
        overlay.add_controller(drag);
        let motion = gtk::EventControllerMotion::new();
        let me = self.me.clone();
        motion.connect_motion(move |_, x, y| {
            if let Some(view) = me.upgrade() {
                view.hover(index, x, y);
            }
        });
        overlay.add_controller(motion);
        Page {
            overlay,
            sizer,
            picture,
            marks,
            top: 0.0,
            height: 0.0,
            width_pt: width,
            height_pt: height,
            drawn: false,
            boxes: None,
            parts: None,
        }
    }

    /// A document is being opened (see [`open_session`]): the one shown goes, and a spinner
    /// shows if opening takes more than a moment.
    pub fn show_loading(&self) {
        self.stop_editing();
        self.clear_picture();
        self.release_document();
        self.spinner.set_visible(false);
        self.stack.set_visible_child_name("loading");
        let me = self.me.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || {
            if let Some(view) = me.upgrade()
                && view.stack.visible_child_name().as_deref() == Some("loading")
            {
                view.spinner.set_visible(true);
            }
        });
        self.changed();
        self.tell_view();
    }

    /// Lets go of the document shown, if any. The engine's part of it (the file, its pictures,
    /// the history) is let go of on another thread: on a large file that takes a while.
    fn release_document(&self) {
        if let Some(OpenDoc { session, .. }) = self.doc.take() {
            std::thread::spawn(move || drop(session));
        }
        self.page_spinner.set_visible(false);
        self.forget_document();
        self.build_rows();
    }

    /// Shows document `id` of `session`, opened from `path` (see [`open_session`]), from its
    /// first page.
    pub fn adopt(&self, path: &str, session: Session, id: DocId) {
        self.adopt_inner(Some(PathBuf::from(path)), path, session, id);
    }

    /// Shows a newly created blank document (`spec`) and immediately starts a blinking cursor
    /// inside its top-left margins so the user can type right away like MS Word.
    pub fn adopt_new(&self, spec: &NewDocSpec, session: Session, id: DocId) {
        self.adopt_inner(None, "Untitled.pdf", session, id);
        self.new_text.set((spec.family, spec.font_size));
        self.type_in_free_room(0, 0.0);
    }

    /// Puts the cursor where a new paragraph can start near `y` points down page `page`, if the
    /// page keeps margins (a document made in Redsnout Editor) and there is no text there. Pictures part
    /// the text area: the free room between them that is nearest `y` counts, so on a page with
    /// nothing on it the cursor goes to the top. Gives whether it did.
    fn type_in_free_room(&self, page: usize, y: f64) -> bool {
        /// Space between a picture and the text under it, in points.
        const GAP: f64 = 6.0;
        let Some((area, size)) = self.doc.borrow().as_ref().and_then(|doc| {
            let [top, right, bottom, left] = doc.session.get(doc.id)?.page_margins(page)?;
            let p = doc.pages.get(page)?;
            let area = [left, top, p.width_pt - right, p.height_pt - bottom];
            Some((area, (p.width_pt, p.height_pt)))
        }) else {
            return false;
        };
        let (family, font_size) = self.new_text.get();
        let taken: Vec<[f64; 4]> = self
            .picture_candidates(page)
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| !pictures::is_background(*r, size))
            .map(|r| [r[0], r[1], r[2], r[3] + GAP])
            .collect();
        let room = pictures::free_room(area, &taken, y, font_size * 2.0);
        let text_there = self.span_parts(page).iter().any(|part| {
            let b = part.bounds();
            b[1] < room[3] && b[3] > room[1]
        });
        if text_there {
            return false;
        }
        let kind = if taken.is_empty() {
            BoxKind::Page
        } else {
            BoxKind::Below
        };
        self.start_new_text_box(page, room, family, font_size, kind);
        true
    }

    /// The page and foot of the selected picture, if its page keeps margins: where typing goes
    /// on when the picture is the last thing that was worked on.
    fn picture_place(&self) -> Option<(usize, f64, f64)> {
        let (page, r) = self.picture.borrow().as_ref().map(|s| (s.page, s.rect))?;
        self.keeps_margins(page).then_some((page, r[0], r[3]))
    }

    fn adopt_inner(&self, path: Option<PathBuf>, label: &str, mut session: Session, id: DocId) {
        session.set_fallback_font(self.objects.fallback.borrow().clone());
        self.stop_editing();
        self.clear_picture();
        self.add_text_mode.set(false);
        self.text_box_drag.set(None);
        self.shape_tool.set(None);
        self.shape_drag.set(None);
        let Some(doc) = session.get(id) else {
            return self.show_error(&format!("{label}: the engine lost the document"));
        };
        self.release_document();
        self.new_text.set((FontFamily::Helvetica, 12.0));
        let sizes: Vec<(f64, f64)> = doc
            .info
            .pages
            .iter()
            .map(|p| (f64::from(p.width), f64::from(p.height)))
            .collect();
        let heights: Vec<f64> = sizes.iter().map(|s| s.1).collect();
        let reflow = reflow_of(doc, &heights);
        let pages: Vec<Page> = sizes
            .iter()
            .enumerate()
            .map(|(index, &(w, h))| self.make_page(index, w, h))
            .collect();
        self.doc.replace(Some(OpenDoc {
            session,
            id,
            path,
            saved_pages: pages.len(),
            pages,
            scale: 0.0,
            undo_maps: Vec::new(),
            redo_maps: Vec::new(),
            undo_joined: Vec::new(),
            caret_log: Vec::new(),
            redo_joined: Vec::new(),
            stale_redo: 0,
            undo_fonts: Vec::new(),
            redo_fonts: Vec::new(),
            reflow,
            undo_reflow: Vec::new(),
            redo_reflow: Vec::new(),
            epoch: 0,
            scan_told: Cell::new(false),
            uneditable_told: Cell::new(false),
            last_cut: None,
            cut_told: RefCell::default(),
            english: RefCell::default(),
            set: RefCell::default(),
        }));
        self.current.set(0);
        self.jump.set(Some((0, 0.0)));
        self.build_rows();
        self.stack.set_visible_child_name("pages");
        self.layout();
        self.scroller.hadjustment().set_value(0.0);
        self.changed();
        if let Some(me) = self.me.upgrade() {
            me.drive_from_environment();
        }
    }

    /// Whether the open document has a file path on disk (false for a newly created untitled doc).
    pub fn has_path(&self) -> bool {
        self.doc.borrow().as_ref().is_some_and(|d| d.path.is_some())
    }

    /// Returns all fonts reported in the open document's info table.
    pub fn document_fonts(&self) -> Vec<FontInfo> {
        self.doc
            .borrow()
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .map(|d| d.info.fonts.clone())
            .unwrap_or_default()
    }

    /// Returns deduplicated `(resource, face_name)` pairs available on the active/current page
    /// via `Document::text_editor_fonts`.
    pub fn page_fonts(&self) -> Vec<(String, String)> {
        let page = self
            .edit
            .borrow()
            .as_ref()
            .map(|e| e.page)
            .unwrap_or_else(|| self.current_page());
        self.fonts_of(page)
    }

    /// The `(resource, face_name)` pairs of page `page`.
    fn fonts_of(&self, page: usize) -> Vec<(String, String)> {
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for f in d.text_editor_fonts(page) {
            if seen.insert(f.resource.clone()) {
                out.push((f.resource, f.face));
            }
        }
        out
    }

    /// Loads a `.ttf`/`.otf` font file into the active page's resources (`Edit::RegisterTextFont`).
    pub fn register_font(&self, bytes: Vec<u8>) -> Result<String, String> {
        self.flush_draft();
        let page = self
            .edit
            .borrow()
            .as_ref()
            .map(|e| e.page)
            .unwrap_or_else(|| self.current_page());
        let before: std::collections::HashSet<String> =
            self.page_fonts().into_iter().map(|(res, _)| res).collect();
        let result = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else {
                return Err("no document is open".into());
            };
            doc.apply(
                Edit::RegisterTextFont {
                    page,
                    bytes: Arc::new(bytes),
                },
                None,
            )
            .map_err(|e| e.to_string())
        };
        result?;
        let added = self
            .page_fonts()
            .into_iter()
            .find(|(res, _)| !before.contains(res))
            .map(|(_, face)| face)
            .unwrap_or_else(|| "Custom font".to_owned());
        self.changed();
        Ok(added)
    }

    pub fn set_add_text_mode(&self, on: bool) {
        if on {
            self.set_object_mode(false);
            self.cancel_shape_tool();
        }
        self.add_text_mode.set(on);
        if !on {
            if let Some((page, _, _, _, _)) = self.text_box_drag.take() {
                self.redraw_page_marks(page);
            }
        } else {
            self.stop_editing();
            self.clear_picture();
            // So that Escape reaches the page and ends the tool again.
            self.cursor_layer.grab_focus();
        }
        self.changed();
    }

    /// Escape, wherever the keyboard focus is: ends the tool that was picked in the toolbar (a
    /// text box or objects) when nothing is being typed or selected. The focus is not on the page
    /// after a click on a toolbar button, so the page's own key handling never sees this key.
    /// Gives whether it did.
    pub fn escape_tool(&self) -> bool {
        if self.cancel_shape_tool() {
            return true;
        }
        if self.edit.borrow().is_some() || self.span.borrow().is_some() {
            return false;
        }
        if self.add_text_mode.get() {
            self.set_add_text_mode(false);
            return true;
        }
        if self.object_mode() {
            // A selection (or a crop) ends first; with none, the tool.
            if self.objects.crop.get().is_some() || !self.objects.chosen.borrow().is_empty() {
                self.object_key(gdk::Key::Escape, gdk::ModifierType::empty());
            } else {
                self.set_object_mode(false);
            }
            return true;
        }
        false
    }

    pub fn add_text_mode(&self) -> bool {
        self.add_text_mode.get()
    }

    pub fn set_spellcheck_enabled(&self, on: bool) {
        self.spellcheck_enabled.set(on);
        self.cursor_layer.queue_draw();
    }

    pub fn spellcheck_enabled(&self) -> bool {
        self.spellcheck_enabled.get()
    }

    /// The keyboard focus goes to the pages: to the caret or what is picked when there is one,
    /// else to the scrolling pages themselves, where Page Up and Down, Ctrl+Home and Ctrl+End
    /// scroll.
    pub fn focus_pages(&self) {
        if self.cursor_layer.parent().is_some() {
            self.cursor_layer.grab_focus();
        } else if let Some(viewport) = self.scroller.child() {
            viewport.grab_focus();
        }
    }

    /// The keyboard focus goes back to the page when the caret, a selection or a picked
    /// picture or object is there (it was taken away by a change of the window's layout).
    pub fn keep_focus(&self) {
        if self.cursor_layer.parent().is_some() && !self.cursor_layer.has_focus() {
            self.cursor_layer.grab_focus();
        }
    }

    /// Returns keyboard focus to the active text editor (e.g. after confirming font size).
    pub fn focus_editor(&self) {
        if self.edit.borrow().is_some() || self.span.borrow().is_some() {
            self.cursor_layer.grab_focus();
        }
    }

    /// Places a brand-new editable text box at `rect_view` (`[x0, y0, x1, y1]` in points, y down)
    /// on `page` and immediately focuses it with a blinking cursor.
    fn start_new_text_box(
        &self,
        page: usize,
        rect_view: [f64; 4],
        family: FontFamily,
        size: f64,
        kind: BoxKind,
    ) {
        self.stop_editing();
        self.clear_picture();
        self.set_object_mode(false);
        self.add_text_mode.set(false);
        let Some((overlay, pw, ph)) = self.doc.borrow().as_ref().and_then(|d| {
            d.pages
                .get(page)
                .map(|p| (p.overlay.clone(), p.width_pt, p.height_pt))
        }) else {
            return;
        };
        let x0 = rect_view[0]
            .min(rect_view[2])
            .clamp(12.0, (pw - 48.0).max(12.0));
        let y0 = rect_view[1]
            .min(rect_view[3])
            .clamp(12.0, (ph - 24.0).max(12.0));
        let x1 = rect_view[0]
            .max(rect_view[2])
            .max(x0 + 72.0)
            .min((pw - 12.0).max(x0 + 36.0));
        let y1 = rect_view[1]
            .max(rect_view[3])
            .max(y0 + size * 2.0)
            .min((ph - 12.0).max(y0 + size * 1.5));
        let rect_view = [x0, y0, x1, y1];
        let base = Format {
            size,
            family: Some(family),
            ..Format::default()
        };
        let draft = Draft::empty(base);
        self.edit.replace(Some(Editing {
            page,
            block: 0,
            new_box: Some(NewBox {
                rect_view,
                family,
                size,
                kind,
            }),
            box_width: Some(x1 - x0),
            rows_made: 0,
            lead_made: 0,
            original: String::new(),
            writing: None,
            good: draft.clone(),
            draft,
            applied: None,
            before: Vec::new(),
            placement: None,
            letters: Vec::new(),
            near_y: y0,
            text_wanted: false,
            click: None,
            family: family.label().to_owned(),
            text_current: true,
            picture_current: true,
            waiting: None,
            shown: None,
            last_caret: Cell::new(None),
            step_left: Cell::new(None),
            picture_due: None,
            pull_tried: None,
            home: None,
            fresh: false,
            unsealed: None,
            step_from: None,
            lines_apart: false,
            held: 0.0,
            left_edge: None,
        }));
        self.fit_cursor_layer();
        overlay.add_overlay(&self.cursor_layer);
        self.cursor_layer.grab_focus();
        self.start_blink();
        self.reveal_cursor();
        self.changed();
    }

    pub fn can_undo(&self) -> bool {
        self.with_doc(|d| d.can_undo().is_some())
    }

    pub fn can_redo(&self) -> bool {
        self.doc.borrow().as_ref().is_some_and(OpenDoc::can_redo)
    }

    /// The warning to show: which font stood in for letters the paragraph's own font lacks,
    /// if the document's latest change (the last step that is not taken back) has such
    /// letters. Undo shows the one before it, redo brings it back.
    pub fn font_warning(&self) -> Option<String> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        fontnote::message(doc.undo_fonts.last()?)
    }

    /// Whether the document has changes that are not saved.
    pub fn is_dirty(&self) -> bool {
        // A new document is a change to the engine from the start; to the user it is not before
        // something is on it.
        self.with_doc(|d| d.dirty) && (self.has_path() || self.can_undo()) || self.typing_waits()
    }

    /// Whether something typed is not in the document yet: the engine is still working on it,
    /// or it waits for the clicked paragraph's letters (see `type_text`). Save was greyed out
    /// then, and Ctrl+S did nothing.
    fn typing_waits(&self) -> bool {
        self.apply_queued.get()
            || self.job.borrow().is_some()
            || self
                .held_steps
                .borrow()
                .iter()
                .any(|h| matches!(h, Held::Text(_)))
    }

    /// Before the document is saved or left: ends the typing with everything typed so far in
    /// the document, and what it pushed past the end of a page moved on, as after a pause.
    /// Gives where the cursor was (see `cursor_back`).
    pub fn finish_typing(&self) -> Option<(usize, f64, f64)> {
        self.release_held_steps(true);
        self.pull_on_pause();
        let cursor = self.cursor_place();
        self.stop_editing();
        // Page after page until one has room; the limit only guards against going on for ever.
        for _ in 0..2 * self.page_count() + 10 {
            let Some(page) = self.push_due.take() else {
                break;
            };
            self.push_on(page);
        }
        cursor
    }

    fn with_doc(&self, f: impl Fn(&pdfcraft_engine::Document) -> bool) -> bool {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .is_some_and(f)
    }

    pub fn undo(&self) {
        let cursor = self.cursor_place().or_else(|| self.picture_place());
        let kept = self.kept_span();
        self.stop_editing();
        // Nothing to take back (typing not yet in the history went into it just now): the
        // caret stays where it was. It was moved to a paragraph typed into earlier.
        if !self.can_undo() {
            if !self.restore_span(kept) {
                self.cursor_back(cursor);
            }
            return;
        }
        // Going back in the history must not be followed by a new change of its own.
        self.pull_due.set(None);
        self.push_due.set(None);
        self.page_foot.borrow_mut().clear();
        self.pushed_by_picture.borrow_mut().clear();
        self.pushed_text.borrow_mut().clear();
        let seen = self.picture_snapshot();
        self.clear_picture();
        let typed = self.typing_step(true);
        self.step(true);
        if self.object_mode() {
            // The select tool stays as it was, with nothing selected. A picture picked the
            // way it is without the tool (or a caret) took the page's layer and sized it to
            // its own frame: the next click with the tool showed no frame and the tool's row
            // showed the greyed picture tools, until the tool was turned off and on.
            return;
        }
        if self.restore_span(kept) {
            return;
        }
        if !typed.is_some_and(|c| self.caret_to(&c, false)) && !self.pick_changed_picture(&seen) {
            self.cursor_back(cursor);
        }
    }

    /// The text selected across paragraphs, to select again after an undo or redo: its two
    /// ends, its pages, whether it is all the text, and the selected letters.
    fn kept_span(&self) -> Option<KeptSpan> {
        let span = self.span.borrow();
        let s = span.as_ref().filter(|s| !s.is_empty())?;
        Some(KeptSpan {
            anchor: s.anchor(),
            head: s.head(),
            pages: s.pages(),
            all: s.is_all(),
            text: s.rich_text().0,
        })
    }

    /// After an undo or redo of a change to the looks of text selected across paragraphs (or
    /// of their alignment), the same text is selected again, as in Word: the selection went and
    /// the formatting row greyed out, so the change could not be made again or another one
    /// tried. Only when the same letters are there: an undo that changed the text leaves no
    /// selection. Gives whether it selected.
    fn restore_span(&self, kept: Option<KeptSpan>) -> bool {
        let Some(kept) = kept else { return false };
        let count = self.page_count();
        if kept.pages.iter().any(|p| *p >= count) {
            return false;
        }
        let Some(mut span) = Span::new(self.span_parts(kept.anchor.page), kept.anchor) else {
            return false;
        };
        for page in &kept.pages {
            if !span.has_page(*page) {
                span.add_page(*page, self.span_parts(*page));
            }
        }
        if kept.all {
            span.select_given();
        } else {
            if !span.holds(kept.anchor) || !span.holds(kept.head) {
                return false;
            }
            span.head_to(kept.head);
        }
        // The same letters; the gaps may differ (a tab after an item's number is read back as
        // a space once the paragraph was rewritten).
        let letters = |text: &str| {
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        };
        if span.is_empty() || letters(&span.rich_text().0) != letters(&kept.text) {
            return false;
        }
        self.show_span(span);
        self.changed();
        true
    }

    pub fn redo(&self) {
        let cursor = self.cursor_place();
        let kept = self.kept_span();
        self.stop_editing();
        if !self.can_redo() {
            if !self.restore_span(kept) {
                self.cursor_back(cursor);
            }
            return;
        }
        self.pull_due.set(None);
        self.push_due.set(None);
        self.page_foot.borrow_mut().clear();
        let seen = self.picture_snapshot();
        self.clear_picture();
        let typed = self.typing_step(false);
        self.step(false);
        // With the select tool on, nothing is picked (see `undo`).
        if self.object_mode() {
            return;
        }
        if self.restore_span(kept) {
            return;
        }
        if !typed.is_some_and(|c| self.caret_to(&c, true)) && !self.pick_changed_picture(&seen) {
            self.cursor_back(cursor);
        }
    }

    /// The boxes (in user space) of the pictures on the pages an undo or redo is likely to
    /// touch, the page in view and the picked picture's: for [`Self::pick_changed_picture`].
    fn picture_snapshot(&self) -> PictureSnapshot {
        let mut pages = vec![self.current_page()];
        if let Some(s) = self.picture.borrow().as_ref()
            && !pages.contains(&s.page)
        {
            pages.push(s.page);
        }
        let boxes = pages
            .into_iter()
            .map(|page| {
                let rects = self
                    .picture_candidates(page)
                    .into_iter()
                    .map(|((_, user), _)| user)
                    .collect();
                (page, rects)
            })
            .collect();
        (self.page_count(), boxes)
    }

    /// After an undo or redo: picks the picture that was put back or moved (one whose box was
    /// not among the pages' pictures before), so the picture tools show for it. Gives whether
    /// there was one.
    fn pick_changed_picture(&self, seen: &PictureSnapshot) -> bool {
        let (count, before) = seen;
        if *count != self.page_count() {
            return false;
        }
        for (page, rects) in before {
            let fresh = self
                .picture_candidates(*page)
                .into_iter()
                .find(|((_, user), _)| !rects.iter().any(|r| objects::off_by(*r, *user) < 0.5));
            if let Some(((which, user), rect)) = fresh {
                self.select_picture(Selected {
                    page: *page,
                    which,
                    rect,
                    user,
                    drag: None,
                });
                return true;
            }
        }
        false
    }

    /// The typing step that an undo (`back`) takes back, or a redo puts back again, with where
    /// the caret was; `None` when the step is no typing.
    fn typing_step(&self, back: bool) -> Option<TypingStep> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        // Steps that belong to the one before them (content pulled back or pushed on to the
        // next page) go with it: undo reaches down to the step they belong to.
        let mut depth = doc.undo_maps.len();
        if back {
            while depth > 1 && doc.undo_joined.get(depth - 1).copied().unwrap_or(false) {
                depth -= 1;
            }
        } else {
            depth += 1;
        }
        let c = doc.caret_log.iter().rev().find(|c| c.depth == depth)?;
        Some((c.page, c.block, c.before, c.after, c.after_in))
    }

    /// Puts the caret (and selection) in the paragraph of a typing step where it was before the
    /// step (`after` false) or after it. Gives whether the paragraph was there to put it in.
    fn caret_to(&self, step: &TypingStep, after: bool) -> bool {
        let &(page, block, before, behind, after_in) = step;
        let mark = if after { behind } else { before };
        let (page, block) = after_in.filter(|_| after).unwrap_or((page, block));
        if page >= self.page_count() || !self.span_parts(page).iter().any(|p| p.block == block) {
            return false;
        }
        self.edit_block_at(
            Place {
                page,
                block,
                at: mark.cursor,
            },
            Vec::new(),
            None,
        );
        if let Some(e) = self.edit.borrow_mut().as_mut() {
            let cursor = e.draft.cursor;
            e.draft
                .put_caret(cursor, mark.anchor.filter(|a| *a <= e.draft.text.len()));
        }
        self.reveal_cursor();
        self.edit.borrow().is_some()
    }

    /// The page the cursor is on and where it is there, in points; `None` when nothing is being
    /// typed into.
    fn cursor_place(&self) -> Option<(usize, f64, f64)> {
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        let caret = e.placement.as_ref().and_then(|p| p.caret(&e.draft));
        let (x, y) = caret.map_or((0.0, e.near_y), |[x0, y0, x1, y1]| {
            ((x0 + x1) / 2.0, (y0 + y1) / 2.0)
        });
        Some((e.page, x, y))
    }

    /// After undo, redo, saving or a deletion: typing goes on near where the cursor was, as in a
    /// word processor.
    fn cursor_back(&self, place: Option<(usize, f64, f64)>) {
        let Some((page, x, y)) = place else { return };
        let Some(last) = self.page_count().checked_sub(1) else {
            return;
        };
        let page = page.min(last);
        self.reopening.set(true);
        if !self.type_in_free_room(page, y) {
            self.cursor_beside(page, x, y, f64::INFINITY);
        }
        self.reopening.set(false);
        self.kept_picture.take();
    }

    fn step(&self, back: bool) {
        self.drop_objects();
        let started = Instant::now();
        let result = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let before = doc.pages.len();
            // Steps that belong together (content pulled back after a deletion) go together.
            let result = if back {
                loop {
                    let joined = doc.undo_joined.last().copied().unwrap_or(false);
                    let result = doc.undo();
                    if !joined || result.is_err() {
                        break result;
                    }
                }
            } else {
                let result = doc.redo();
                while result.is_ok()
                    && doc.redo_joined.last().copied().unwrap_or(false)
                    && doc.can_redo()
                    && doc.redo().is_ok()
                {}
                result
            };
            result.map(|map| {
                for page in &mut doc.pages {
                    page.drawn = false;
                    page.boxes = None;
                }
                // The engine's page list is the truth: if it does not match what the history
                // said, pages are matched by place.
                let now = doc.engine_sizes().len();
                match map {
                    Some(m) if m.new_count() == now && m.old_count() == before => Some(m),
                    _ if now != before => Some(PageMap::by_place(before, now)),
                    _ => None,
                }
            })
        };
        self.finish_step(result, started);
    }

    fn finish_step(
        &self,
        result: Result<Option<PageMap>, pdfcraft_engine::EditError>,
        started: Instant,
    ) {
        match result {
            Ok(Some(map)) => {
                self.restructure(&map);
                // No page went anywhere: what changed is how they look (they were turned).
                if map.is_still() {
                    (0..map.new_count()).for_each(|page| self.page_edited(page));
                }
                eprintln!(
                    "redsnout-editor: {} pages after undo or redo of a change of pages, in {} ms",
                    map.new_count(),
                    started.elapsed().as_millis()
                );
            }
            // Any page may have changed.
            Ok(None) => {
                if let Some(results) = self.search.borrow_mut().as_mut() {
                    results.forget_all();
                }
                self.redraw_marks();
                self.tell_search();
                for f in self.on_page_changed.borrow().iter() {
                    (0..self.page_count()).for_each(f);
                }
            }
            Err(e) => self.report(&e.to_string()),
        }
        self.request_pages();
        self.changed();
    }

    /// Writes the document over the file it was opened from.
    pub fn save(&self) {
        let cursor = self.finish_typing();
        let result = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let Some(path) = doc.path.clone() else {
                return;
            };
            save_to_path(doc, &path)
        };
        if let Err(e) = result {
            self.report(&e);
        }
        // Saving gives the engine a new drawing queue: tell it again what is still wanted
        // (search texts, thumbnails).
        self.request_pages();
        self.changed();
        self.cursor_back(cursor);
    }

    /// Writes the document to `path`, rebasing the open document onto that file. Returns `true`
    /// on success.
    pub fn save_as(&self, path: &Path) -> bool {
        let cursor = self.finish_typing();
        let result = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else {
                return false;
            };
            save_to_path(doc, path)
        };
        let ok = match result {
            Ok(()) => true,
            Err(e) => {
                self.report(&e);
                false
            }
        };
        self.request_pages();
        self.changed();
        self.cursor_back(cursor);
        ok
    }

    /// Runs an edit that moves pages: it is one undo step; the pages, thumbnails, search and
    /// current page follow `map`. Typing into a paragraph ends first. Gives whether it worked
    /// (a failure is reported).
    fn restructuring(&self, edit: Edit, map: PageMap) -> bool {
        self.stop_editing();
        self.clear_picture();
        let started = Instant::now();
        let (result, now) = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else {
                return false;
            };
            let result = doc.apply(edit, Some(map.clone()));
            (result, doc.engine_sizes().len())
        };
        if let Err(e) = result {
            self.report(&e.to_string());
            return false;
        }
        // The engine's page list is the truth.
        let map = if map.new_count() == now {
            map
        } else {
            PageMap::by_place(map.old_count(), now)
        };
        self.restructure(&map);
        self.request_pages();
        self.changed();
        eprintln!(
            "redsnout-editor: {} pages after a change of pages, in {} ms",
            now,
            started.elapsed().as_millis()
        );
        true
    }

    /// The pages sorted, without repeats and without numbers past the end.
    fn clean_pages(&self, pages: &[usize]) -> Vec<usize> {
        let count = self.page_count();
        let mut pages: Vec<usize> = pages.iter().copied().filter(|&p| p < count).collect();
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    /// Deletes pages (counted from 0), never all of them. One undo step.
    pub fn delete_pages(&self, pages: &[usize]) -> bool {
        let pages = self.clean_pages(pages);
        let count = self.page_count();
        if !pagemap::can_delete(count, &pages) {
            return false;
        }
        let map = PageMap::delete(count, &pages);
        self.restructuring(Edit::DeletePages { pages }, map)
    }

    /// Moves each of the pages one place up (or down); a page that is not selected trades
    /// places with the selected block beside it. One undo step.
    pub fn shift_pages(&self, pages: &[usize], up: bool) -> bool {
        let pages = self.clean_pages(pages);
        let (map, moves) = PageMap::shift(self.page_count(), &pages, up);
        let mut edits: Vec<Edit> = moves
            .into_iter()
            .map(|(page, to)| Edit::MovePages {
                pages: vec![page],
                to,
            })
            .collect();
        let edit = match edits.len() {
            0 => return false,
            1 => edits.remove(0),
            _ => Edit::Batch {
                label: "Move pages".to_owned(),
                edits,
            },
        };
        self.restructuring(edit, map)
    }

    /// Moves the pages so that they start at `to` in the document without them (the
    /// engine's meaning), keeping their order. One undo step.
    pub fn move_pages_to(&self, pages: &[usize], to: usize) -> bool {
        let pages = self.clean_pages(pages);
        let count = self.page_count();
        if pages.is_empty() {
            return false;
        }
        let map = PageMap::move_to(count, &pages, to);
        if (0..count).all(|p| map.origin(p) == Some(p)) {
            return false;
        }
        self.restructuring(Edit::MovePages { pages, to }, map)
    }

    /// Turns the pages clockwise by `degrees` (a multiple of 90; negative turns them the other
    /// way). One undo step.
    pub fn rotate_pages(&self, pages: &[usize], degrees: i64) -> bool {
        let pages = self.clean_pages(pages);
        if pages.is_empty() {
            return false;
        }
        let count = self.page_count();
        let edit = Edit::RotatePages {
            pages: pages.clone(),
            degrees,
        };
        // The pages stay where they are, but a turned page has another shape.
        if !self.restructuring(edit, PageMap::by_place(count, count)) {
            return false;
        }
        for page in pages {
            self.page_edited(page);
        }
        true
    }

    /// Copies of the pages, after the last of them. One undo step. Gives the first copy.
    pub fn duplicate_pages(&self, pages: &[usize]) -> Option<usize> {
        let pages = self.clean_pages(pages);
        let at = pages.last()? + 1;
        let map = PageMap::insert(self.page_count(), at, pages.len());
        let edit = Edit::DuplicatePages {
            pages,
            at: Some(at),
        };
        self.restructuring(edit, map).then_some(at)
    }

    /// The size of every page as it is shown, in points.
    pub fn page_sizes(&self) -> Vec<(f64, f64)> {
        let guard = self.doc.borrow();
        guard.as_ref().map_or_else(Vec::new, OpenDoc::engine_sizes)
    }

    /// The pages that show nothing.
    pub fn blank_pages(&self) -> Vec<usize> {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .map_or_else(Vec::new, |d| d.detect_blank_pages())
    }

    /// A blank page after page `page`, in that page's size. One undo step. Gives its number.
    pub fn insert_blank_after(&self, page: usize) -> Option<usize> {
        let count = self.page_count();
        let (width, height) = {
            let guard = self.doc.borrow();
            let doc = guard.as_ref()?;
            *doc.engine_sizes().get(page.min(count.checked_sub(1)?))?
        };
        let at = (page + 1).min(count);
        let edit = Edit::InsertBlankPage { at, width, height };
        self.restructuring(edit, PageMap::insert(count, at, 1))
            .then_some(at)
    }

    /// The PDF file `path`, whose pages are to come into this document: its name, its bytes
    /// and how many pages it has. A file that can't be read is reported.
    fn other_pdf(&self, path: &Path) -> Option<(String, Arc<Vec<u8>>, usize)> {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let bytes = match std::fs::read(path) {
            Ok(b) => Arc::new(b),
            Err(e) => {
                self.report(&format!("{}: {e}", path.display()));
                return None;
            }
        };
        self.stop_editing();
        let count = {
            let guard = self.doc.borrow();
            guard.as_ref()?.session.page_count_of(&name, &bytes)
        };
        match count {
            Ok(count) => Some((name, bytes, count)),
            // The engine's message names the file itself.
            Err(e) => {
                self.report(&e.to_string());
                None
            }
        }
    }

    /// Puts all pages of the PDF file `path` in at `at` (0 puts them first). One undo step.
    /// Gives how many pages came in.
    pub fn insert_pdf(&self, path: &Path, at: usize) -> Option<usize> {
        let (name, bytes, added) = self.other_pdf(path)?;
        let count = self.page_count();
        let at = at.min(count);
        let edit = Edit::InsertPagesFrom {
            name,
            bytes,
            pages: None,
            at,
            field_conflicts: Default::default(),
        };
        self.restructuring(edit, PageMap::insert(count, at, added))
            .then_some(added)
    }

    /// Turns the order of the pages round among themselves; of all pages when fewer than two
    /// are named. One undo step.
    pub fn reverse_pages(&self, pages: &[usize]) -> bool {
        let count = self.page_count();
        let mut pages = self.clean_pages(pages);
        if pages.len() < 2 {
            pages = (0..count).collect();
        }
        if pages.len() < 2 {
            return false;
        }
        let map = PageMap::reverse(count, &pages);
        self.restructuring(Edit::ReversePages { pages }, map)
    }

    /// Lets the two pages trade places. One undo step.
    pub fn swap_pages(&self, pages: &[usize]) -> bool {
        let pages = self.clean_pages(pages);
        let [a, b] = pages[..] else { return false };
        let map = PageMap::swap(self.page_count(), a, b);
        self.restructuring(Edit::SwapPages { a, b }, map)
    }

    /// Weaves the pages of the PDF file `path` in between this document's: one of this, one of
    /// that. With `reverse_second` the file is taken from its last page to its first. One undo
    /// step.
    pub fn interleave_pdf(&self, path: &Path, reverse_second: bool) -> bool {
        let Some((name, bytes, added)) = self.other_pdf(path) else {
            return false;
        };
        let map = PageMap::interleave(self.page_count(), added);
        let edit = Edit::InterleavePages {
            name,
            bytes,
            reverse_second,
        };
        self.restructuring(edit, map)
    }

    /// Puts the first pages of the PDF file `path`, in order, in place of the pages. A file with
    /// too few pages changes nothing. One undo step.
    pub fn replace_pages(&self, pages: &[usize], path: &Path) -> bool {
        let pages = self.clean_pages(pages);
        if pages.is_empty() {
            return false;
        }
        let Some((name, bytes, there)) = self.other_pdf(path) else {
            return false;
        };
        if there < pages.len() {
            let message = format!(
                "Nothing was replaced: {name} has {there} page{}, and {} are selected",
                if there == 1 { "" } else { "s" },
                pages.len()
            );
            eprintln!("redsnout-editor: {message}");
            self.notify(&message);
            return false;
        }
        let count = self.page_count();
        let edit = Edit::ReplacePages {
            pages: pages.clone(),
            name,
            bytes,
            src_pages: (0..pages.len()).collect(),
        };
        if !self.restructuring(edit, PageMap::by_place(count, count)) {
            return false;
        }
        // What made room for pictures on the old content is no part of the new one (undo
        // brings it back).
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            doc.reflow.retain(|page, _| !pages.contains(page));
        }
        for page in pages {
            self.page_edited(page);
        }
        true
    }

    /// How far each page is shown turned, clockwise, in degrees.
    fn page_rotations(&self) -> Vec<i64> {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .map_or_else(Vec::new, |d| {
                d.info.pages.iter().map(|p| i64::from(p.rotation)).collect()
            })
    }

    /// Applies `edits`, which change how `pages` look and move none, as one undo step.
    fn reshape_pages(&self, pages: &[usize], label: &str, mut edits: Vec<Edit>) -> bool {
        let edit = match edits.len() {
            0 => return false,
            1 => edits.remove(0),
            _ => Edit::Batch {
                label: label.to_owned(),
                edits,
            },
        };
        let count = self.page_count();
        if !self.restructuring(edit, PageMap::by_place(count, count)) {
            return false;
        }
        for &page in pages {
            self.page_foot.borrow_mut().remove(&page);
            self.page_edited(page);
        }
        true
    }

    /// Gives the pages the size `width` by `height` in points, as they are seen. One undo
    /// step.
    pub fn resize_pages(&self, pages: &[usize], width: f64, height: f64, scale: bool) -> bool {
        let pages = self.clean_pages(pages);
        let rotations = self.page_rotations();
        // A page shown on its side is stored with width and height the other way round.
        let (sideways, upright): (Vec<usize>, Vec<usize>) = pages
            .iter()
            .partition(|&&p| rotations.get(p).is_some_and(|r| r.rem_euclid(180) == 90));
        let edits = [(upright, width, height), (sideways, height, width)]
            .into_iter()
            .filter(|(pages, ..)| !pages.is_empty())
            .map(|(pages, width, height)| Edit::ResizePages {
                pages,
                width,
                height,
                scale_content: scale,
            })
            .collect();
        if !self.reshape_pages(&pages, "Change page size", edits) {
            return false;
        }
        // Where text made room for pictures was measured on the old page (undo brings it
        // back).
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            doc.reflow.retain(|page, _| !pages.contains(page));
        }
        true
    }

    /// Whether any of the pages is cropped.
    pub fn any_cropped(&self, pages: &[usize]) -> bool {
        let guard = self.doc.borrow();
        let boxes = guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .map_or_else(Vec::new, |d| d.page_boxes());
        pages
            .iter()
            .filter_map(|&p| boxes.get(p))
            .any(|b| b[0] != b[1])
    }

    /// Cuts `margins` (points; left, top, right, bottom, as seen) off the pages, measured
    /// from the edges of the whole page; `None` takes their crop away. One undo step.
    pub fn crop_pages(&self, pages: &[usize], margins: Option<[f64; 4]>) -> bool {
        let pages = self.clean_pages(pages);
        if pages.is_empty() {
            return false;
        }
        let edits = match margins {
            None => vec![Edit::SetPageBox {
                pages: pages.clone(),
                which: PageBox::Crop,
                spec: BoxSpec::Remove,
            }],
            // Turned pages take the margins on other sides.
            Some(seen) => {
                let rotations = self.page_rotations();
                let mut turned: std::collections::BTreeMap<i64, Vec<usize>> = Default::default();
                for &page in &pages {
                    let rotation = rotations.get(page).copied().unwrap_or(0).rem_euclid(360);
                    turned.entry(rotation).or_default().push(page);
                }
                turned
                    .into_iter()
                    .map(|(rotation, pages)| Edit::SetPageBox {
                        pages,
                        which: PageBox::Crop,
                        spec: BoxSpec::Margins(pagesetup::stored_margins(seen, rotation)),
                    })
                    .collect()
            }
        };
        self.reshape_pages(&pages, "Crop pages", edits)
    }

    /// Gives the pages labels: `prefix` and a number in `style`, counted from `first` in the
    /// pages' order. The other pages keep theirs. One undo step.
    pub fn number_pages(
        &self,
        pages: &[usize],
        style: LabelStyle,
        prefix: &str,
        first: u32,
    ) -> bool {
        let pages = self.clean_pages(pages);
        let mut next = first.max(1);
        let edits = pagesetup::runs(&pages)
            .into_iter()
            .map(|(from, to)| {
                let edit = Edit::NumberPages {
                    from,
                    to,
                    style,
                    prefix: prefix.to_owned(),
                    first: next,
                };
                next = next.saturating_add(u32::try_from(to - from + 1).unwrap_or(u32::MAX));
                edit
            })
            .collect();
        self.reshape_pages(&pages, "Number pages", edits)
    }

    /// Every page's label, if the document numbers any page other than 1, 2, 3 by place.
    pub fn page_labels(&self) -> Option<Vec<String>> {
        let guard = self.doc.try_borrow().ok()?;
        let doc = guard.as_ref()?;
        let pages = &doc.session.get(doc.id)?.info.pages;
        let plain = pages
            .iter()
            .enumerate()
            .all(|(i, p)| is_plain_label(&p.label, i));
        (!plain).then(|| pages.iter().map(|p| p.label.clone()).collect())
    }

    /// The pages with a header or footer Redsnout Editor can take away.
    pub fn headed_pages(&self) -> Vec<usize> {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .map_or_else(Vec::new, |d| d.pages_marked(MarkKind::HeaderFooter))
    }

    /// Puts a header and footer on `pages`, in place of those they have. Gives the pages
    /// changed.
    pub fn add_header_footer(&self, pages: &[usize], asked: &HeadFoot) -> Vec<usize> {
        let chosen = self.clean_pages(pages);
        let settings = asked.settings();
        if let Some(letter) = settings.first_undrawable() {
            self.notify(&format!("No installed font can draw “{letter}”"));
            return Vec::new();
        }
        let mut edits = Vec::new();
        let mut pages = chosen.clone();
        if asked.skip_first {
            pages.retain(|&p| p != 0);
            // One it already has goes.
            if chosen.contains(&0) && self.headed_pages().contains(&0) {
                edits.push(Edit::RemoveMarksOnPages {
                    pages: vec![0],
                    kind: MarkKind::HeaderFooter,
                });
            }
        }
        if pages.is_empty() {
            self.notify("There is no page to put it on");
            return Vec::new();
        }
        edits.push(Edit::AddHeaderFooter {
            pages,
            settings,
            replace: true,
        });
        if self.reshape_pages(&chosen, "Add header and footer", edits) {
            chosen
        } else {
            Vec::new()
        }
    }

    /// Takes the headers and footers off `pages` that Redsnout Editor put there. Gives the pages
    /// changed.
    pub fn remove_header_footer(&self, pages: &[usize]) -> Vec<usize> {
        let mut headed = self.headed_pages();
        headed.retain(|p| pages.contains(p));
        if headed.is_empty() {
            self.notify("These pages have no header or footer added in Redsnout Editor");
            return headed;
        }
        let edit = Edit::RemoveMarksOnPages {
            pages: headed.clone(),
            kind: MarkKind::HeaderFooter,
        };
        if self.reshape_pages(&headed, "Remove header and footer", vec![edit]) {
            headed
        } else {
            Vec::new()
        }
    }

    /// Writes the document into `folder` as new PDF files of `per_file` pages each, named
    /// after it with a number. No file is written over. The open document is not changed. Gives
    /// how many files were written.
    pub fn split_into_files(&self, per_file: usize, folder: &Path) -> Option<usize> {
        if per_file == 0 {
            return None;
        }
        self.stop_editing();
        let (parts, stem) = {
            let guard = self.doc.borrow();
            let doc = guard.as_ref()?;
            let stem = doc.path.as_deref().and_then(Path::file_stem).map_or_else(
                || "Document".to_owned(),
                |s| s.to_string_lossy().into_owned(),
            );
            let by = pdfcraft_engine::SplitBy::PageCount(per_file);
            (doc.session.split(doc.id, &by), stem)
        };
        let parts = match parts {
            Ok(parts) => parts,
            Err(e) => {
                self.report(&e.to_string());
                return None;
            }
        };
        // A link that leads nowhere counts as taken too: writing would go where it points.
        let paths = part_paths(folder, &stem, parts.len(), |p| p.symlink_metadata().is_ok());
        for ((_, _, bytes), path) in parts.iter().zip(&paths) {
            if let Err(e) = crate::props::write_through_temporary(path, bytes) {
                self.report(&e);
                return None;
            }
        }
        Some(parts.len())
    }

    /// Writes the pages (counted from 0) as a new PDF file `path`. The open document is not
    /// changed.
    pub fn save_pages_as(&self, pages: &[usize], path: &std::path::Path) -> bool {
        let pages = self.clean_pages(pages);
        if pages.is_empty() {
            return false;
        }
        let bytes = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else {
                return false;
            };
            doc.session.extract(doc.id, &pages)
        };
        let result = bytes
            .map_err(|e| e.to_string())
            .and_then(|b| crate::props::write_through_temporary(path, &b));
        match result {
            Ok(()) => true,
            Err(e) => {
                self.report(&e);
                false
            }
        }
    }

    /// Calls `f` with the steps of a drive script that the Organize Pages view does.
    pub fn connect_drive_organize(&self, f: impl Fn(&OrganizeStep) + 'static) {
        self.on_drive_organize.replace(Some(Box::new(f)));
    }

    /// Calls `f` after pages were deleted, moved or added, and after that was undone or redone.
    pub fn connect_pages_changed(&self, f: impl Fn(&PageMap) + 'static) {
        self.on_pages_changed.borrow_mut().push(Box::new(f));
    }

    /// The pages of the document no longer are the ones the view was built for: builds them
    /// again, and carries the current page, the search and the thumbnails over (`map` says
    /// where each page went).
    fn restructure(&self, map: &PageMap) {
        self.clear_picture();
        self.forget_objects();
        let old_current = self.current_page();
        let sizes = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            doc.engine_sizes()
        };
        let pages: Vec<Page> = sizes
            .iter()
            .enumerate()
            .map(|(i, &(w, h))| self.make_page(i, w, h))
            .collect();
        let count = pages.len();
        {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            doc.pages = pages;
        }
        let page = map.follow(old_current).min(count.saturating_sub(1));
        let mode = self.mode.get();
        self.current.set(spread_start(page, mode));
        self.jump
            .set((mode == ViewMode::Scroll).then_some((page, 0.0)));
        self.reveal.set(None);
        if let Some(results) = self.search.borrow_mut().as_mut() {
            results.remap(map);
        }
        self.thumbs.borrow_mut().clear();
        self.build_rows();
        self.layout();
        self.redraw_marks();
        self.tell_search();
        for f in self.on_pages_changed.borrow().iter() {
            f(map);
        }
        self.told.set(None);
        self.tell_view();
    }

    /// How many pages the file on disk has (as opened or last saved); 0 with none open.
    pub fn saved_page_count(&self) -> usize {
        self.doc.borrow().as_ref().map_or(0, |d| d.saved_pages)
    }

    /// How many pages the open document has (0 with none open).
    pub fn page_count(&self) -> usize {
        self.doc.borrow().as_ref().map_or(0, |d| d.pages.len())
    }

    /// The current page, counted from 0. In the double view it is the left page of the
    /// spread; in the scrolling view the page a quarter of the way down the window (or the
    /// page last gone to, until the view is scrolled).
    pub fn current_page(&self) -> usize {
        let count = self.page_count();
        if count == 0 {
            return 0;
        }
        if self.mode.get() != ViewMode::Scroll {
            return self.current.get().min(count - 1);
        }
        if let Some((page, _)) = self.jump.get() {
            return page.min(count - 1);
        }
        let adjustment = self.scroller.vadjustment();
        let y = adjustment.value() + adjustment.page_size() / 4.0;
        let guard = self.doc.borrow();
        let Some(doc) = guard.as_ref() else { return 0 };
        let spans: Vec<(f64, f64)> = doc.pages.iter().map(|p| (p.top, p.height)).collect();
        page_at(&spans, y)
    }

    /// Goes to page `n` (counted from 0): in the scrolling view its top comes to the top of the
    /// window; in the single and double views it (or its spread) replaces the pages shown.
    /// Typing into a paragraph ends first; what was typed stays.
    pub fn go_to_page(&self, n: usize) {
        let count = self.page_count();
        if count == 0 {
            return;
        }
        self.stop_editing();
        self.reveal.set(None);
        let n = n.min(count - 1);
        match self.mode.get() {
            ViewMode::Scroll => {
                let top = self.doc.borrow().as_ref().map_or(0.0, |d| d.pages[n].top);
                self.jump.set(Some((n, 0.0)));
                self.scroll_to(top - f64::from(GAP));
            }
            mode => {
                let start = spread_start(n, mode);
                if start != self.current.get() {
                    self.current.set(start);
                    self.layout();
                }
                self.scroller.vadjustment().set_value(0.0);
                self.scroller.hadjustment().set_value(0.0);
            }
        }
        self.request_pages();
        self.tell_view();
    }

    /// The next page, or in the double view the next spread.
    pub fn next_page(&self) {
        let count = self.page_count();
        if count > 0 {
            self.go_to_page(next_target(self.current_page(), count, self.mode.get()));
        }
    }

    /// The previous page, or in the double view the previous spread.
    pub fn prev_page(&self) {
        let count = self.page_count();
        if count > 0 {
            self.go_to_page(prev_target(self.current_page(), self.mode.get()));
        }
    }

    pub fn view_mode(&self) -> ViewMode {
        self.mode.get()
    }

    /// Changes the view, keeping the current page. Typing into a paragraph ends first.
    pub fn set_view_mode(&self, mode: ViewMode) {
        if mode == self.mode.get() {
            return;
        }
        // The pages are laid out anew, so typing stops; the caret (and a selection inside its
        // paragraph) comes back where it was afterwards. Letters typed after a change of view
        // went nowhere, and the text tools stayed greyed until a click.
        let caret = self.caret_place();
        let anchor = self.edit.borrow().as_ref().and_then(|e| e.draft.anchor);
        self.stop_editing();
        self.reveal.set(None);
        let page = caret.map_or_else(|| self.current_page(), |(page, ..)| page);
        self.mode.set(mode);
        self.current.set(spread_start(page, mode));
        self.jump
            .set((mode == ViewMode::Scroll).then_some((page, 0.0)));
        self.build_rows();
        self.layout();
        if mode != ViewMode::Scroll {
            self.scroller.vadjustment().set_value(0.0);
            self.scroller.hadjustment().set_value(0.0);
        }
        if let Some((page, block, at)) = caret {
            self.edit_block_at(Place { page, block, at }, Vec::new(), None);
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                let cursor = e.draft.cursor;
                e.draft.put_caret(cursor, anchor);
            }
        }
        self.tell_view();
    }

    /// Where page `n` is on screen, in `target`'s coordinates, and whether its picture is
    /// drawn; `None` until the page is laid out at its size (a frame after the document is
    /// shown or the page gone to).
    pub fn page_place(
        &self,
        n: usize,
        target: &impl IsA<gtk::Widget>,
    ) -> Option<(gtk::graphene::Rect, bool)> {
        if self.stack.visible_child_name().as_deref() != Some("pages") {
            return None;
        }
        if self.layout_queued.get() {
            return None;
        }
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let page = doc.pages.get(n)?;
        // Not while the pages still have a fit worked out before the window had its size.
        if self.zoom.get() == Zoom::Fit {
            let count = doc.pages.len();
            let shown = match self.mode.get() {
                ViewMode::Scroll => 0..count,
                mode => spread(self.current.get().min(count.saturating_sub(1)), count, mode),
            };
            let fit = self.fit_factor(doc, shown)?;
            if (fit - self.factor.get()).abs() > 1e-6 {
                return None;
            }
        }
        let (want_w, want_h) = page.sizer.size_request();
        if !page.sizer.is_mapped() || page.sizer.width() != want_w || page.sizer.height() != want_h
        {
            return None;
        }
        let bounds = page.sizer.compute_bounds(target)?;
        Some((bounds, page.drawn))
    }

    /// Roughly where a page `aspect` times as wide as it is tall will be shown, in `target`'s
    /// coordinates, before any document is open: fitted to the window as the view in use
    /// fits pages. `None` while the view has no size.
    pub fn estimated_place(
        &self,
        aspect: f64,
        target: &impl IsA<gtk::Widget>,
    ) -> Option<gtk::graphene::Rect> {
        let (width, height) = (
            // The stack, not the scroller: the scroller has no size while "loading" shows.
            f64::from(self.stack.width()),
            f64::from(self.stack.height() - self.bottom_inset.get()),
        );
        let room = 2.0 * f64::from(GAP) + 1.0;
        if width <= room || height <= room || !(aspect.is_finite() && aspect > 0.0) {
            return None;
        }
        let mode = self.mode.get();
        let size_pt = (aspect * 1000.0, 1000.0);
        let factor = fit_zoom(mode, &[size_pt], width - room, height - room);
        let per_point = PX_PER_POINT * factor;
        let (w, h) = (size_pt.0 * per_point, size_pt.1 * per_point);
        let x = ((width - w) / 2.0).max(f64::from(GAP));
        let y = match mode {
            ViewMode::Scroll => f64::from(GAP),
            _ => ((height - h) / 2.0).max(f64::from(GAP)),
        };
        let at = self
            .stack
            .compute_point(target, &gtk::graphene::Point::new(x as f32, y as f32))?;
        Some(gtk::graphene::Rect::new(at.x(), at.y(), w as f32, h as f32))
    }

    /// Whether the zoom is "fit" (it then follows the window's size).
    pub fn is_zoom_fit(&self) -> bool {
        self.zoom.get() == Zoom::Fit
    }

    /// The zoom in use now; 1.0 is 100 %. With "fit" it is the size the fit works out to.
    pub fn zoom_level(&self) -> f64 {
        self.factor.get()
    }

    /// One step larger (x1.25), up to 500 %. Typing into a paragraph ends first.
    pub fn zoom_in(&self) {
        self.set_zoom(Zoom::Manual(step_zoom(self.factor.get(), true)));
    }

    /// One step smaller (/1.25), down to 25 %. Typing into a paragraph ends first.
    pub fn zoom_out(&self) {
        self.set_zoom(Zoom::Manual(step_zoom(self.factor.get(), false)));
    }

    /// Fits the page (or the spread) into the window; in the scrolling view the page width.
    /// Typing into a paragraph ends first.
    pub fn zoom_fit(&self) {
        self.set_zoom(Zoom::Fit);
    }

    /// Shows the pages at their own size (100 %), or as wide as the window when that is less, as
    /// a word processor does. Typing into a paragraph ends first.
    pub fn zoom_natural(&self) {
        self.set_zoom(Zoom::Natural);
    }

    /// Zooms to `factor` (1.0 is 100 %). Typing into a paragraph ends first.
    pub fn zoom_to(&self, factor: f64) {
        self.set_zoom(Zoom::Manual(factor.clamp(MIN_ZOOM, MAX_ZOOM)));
    }

    fn set_zoom(&self, zoom: Zoom) {
        self.end_hand_zoom();
        self.stop_editing();
        self.reveal.set(None);
        self.zoom.set(zoom);
        self.layout();
    }

    /// Puts the pages into the column's rows for the current view: one page a row, or two
    /// facing pages a row in the double view.
    fn build_rows(&self) {
        while let Some(row) = self.column.first_child() {
            while let Some(page) = row.first_child() {
                if let Some(row) = row.downcast_ref::<gtk::Box>() {
                    row.remove(&page);
                } else {
                    page.unparent();
                }
            }
            self.column.remove(&row);
        }
        let mut rows = Vec::new();
        if let Some(doc) = self.doc.borrow().as_ref() {
            let per_row = if self.mode.get() == ViewMode::Double {
                2
            } else {
                1
            };
            for pages in doc.pages.chunks(per_row) {
                let row = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(GAP)
                    .halign(gtk::Align::Center)
                    .build();
                for page in pages {
                    row.append(&page.overlay);
                }
                self.column.append(&row);
                rows.push(row);
            }
        }
        self.rows.replace(rows);
    }

    /// Works out the zoom later, once the window's new size is settled.
    fn queue_layout(&self) {
        if self.layout_queued.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::idle_add_local_once(move || {
            if let Some(view) = me.upgrade() {
                view.layout();
            }
        });
    }

    /// The zoom that fits pages `shown` of `doc` to the window now; `None` while the window
    /// has no size.
    fn fit_factor(&self, doc: &OpenDoc, shown: Range<usize>) -> Option<f64> {
        let sizes: Vec<(f64, f64)> = doc.pages[shown]
            .iter()
            .map(|p| (p.width_pt, p.height_pt))
            .collect();
        let room = 2.0 * f64::from(GAP) + 1.0;
        let inset = f64::from(self.bottom_inset.get());
        let (width, height) = (
            self.scroller.hadjustment().page_size(),
            self.scroller.vadjustment().page_size(),
        );
        (width > room && height > room + inset)
            .then(|| fit_zoom(self.mode.get(), &sizes, width - room, height - room - inset))
    }

    /// The zoom that shows pages `shown` of `doc` at their own size, or as wide as the window
    /// when that is less.
    fn natural_factor(&self, doc: &OpenDoc, shown: Range<usize>) -> f64 {
        let sizes: Vec<(f64, f64)> = doc.pages[shown]
            .iter()
            .map(|p| (p.width_pt, p.height_pt))
            .collect();
        let width = self.scroller.hadjustment().page_size() - 2.0 * f64::from(GAP) - 1.0;
        if width <= 0.0 {
            return 1.0;
        }
        fit_zoom(self.mode.get(), &sizes, width, f64::INFINITY).min(1.0)
    }

    /// Sizes the pages for the zoom in use and shows the rows the view wants. In the scrolling
    /// view the part of the page at the window's top stays there.
    fn layout(&self) {
        self.layout_queued.set(false);
        let mode = self.mode.get();
        let (hadjustment, vadjustment) = (self.scroller.hadjustment(), self.scroller.vadjustment());
        // The zoom the pages have now, before this layout.
        let old_factor = self.factor.get();
        let hand = self.hand_zoom.spot.get();
        let target = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let count = doc.pages.len();
            let current = self.current.get().min(count.saturating_sub(1));
            let shown = match mode {
                ViewMode::Scroll => 0..count,
                _ => spread(current, count, mode),
            };
            let factor = match self.zoom.get() {
                Zoom::Manual(factor) => factor,
                // The window has no size yet: keep the zoom until it has.
                Zoom::Fit => self
                    .fit_factor(doc, shown)
                    .unwrap_or_else(|| self.factor.get()),
                Zoom::Natural => self.natural_factor(doc, shown),
            };
            self.factor.set(factor);
            let gap = f64::from(GAP);
            let old_pixels = |pt: f64| {
                f64::from(pdfcraft_render::device_pixels(
                    pt as f32,
                    (PX_PER_POINT * old_factor) as f32,
                ))
            };
            // In the scrolling view a page narrower than the window is centred in the window
            // (not in the column, which a wider page makes wider); a wider page makes its row,
            // and so the column, wider, and is reached by scrolling sideways.
            let row_least = if mode == ViewMode::Scroll {
                (hadjustment.page_size() - 2.0 * gap).max(0.0)
            } else {
                0.0
            };
            // A zoom by hand: the spot of the page under the pointer, before the sizes change.
            // In the scrolling view it is a place on the page under it; in the other views a
            // place on the pages shown, which the window centres while they are smaller.
            let shown_size = |pages: &[Page], pixels: &dyn Fn(f64) -> f64| {
                let pages = &pages[spread(current, count, mode)];
                let width: f64 = pages.iter().map(|p| pixels(p.width_pt)).sum::<f64>()
                    + gap * pages.len().saturating_sub(1) as f64;
                let height = pages
                    .iter()
                    .map(|p| pixels(p.height_pt))
                    .fold(0.0, f64::max);
                (width, height)
            };
            let inset = f64::from(self.bottom_inset.get());
            let spread_stretches = |size: (f64, f64)| {
                (
                    (
                        zoom::centred_start(hadjustment.page_size(), size.0, gap, gap),
                        size.0,
                    ),
                    (
                        zoom::centred_start(vadjustment.page_size(), size.1, gap, gap + inset),
                        size.1,
                    ),
                )
            };
            // The spot held since the gesture began, if it is still meant to be at `before`.
            let held = self.hand_zoom.held.get();
            let hand_spot = hand.filter(|_| count > 0).map(|(before, after)| {
                let scroll = mode == ViewMode::Scroll;
                if let Some(held) = held
                    && held.at == before
                    && held.page.is_some() == scroll
                    && held.page.is_none_or(|p| p < count)
                {
                    return (held.page, held.fraction, after);
                }
                let (page, (h, v)) = if scroll {
                    let spans: Vec<(f64, f64)> =
                        doc.pages.iter().map(|p| (p.top, p.height)).collect();
                    let page = page_at(&spans, vadjustment.value() + before.1);
                    let p = &doc.pages[page];
                    let width = old_pixels(p.width_pt);
                    let left = gap + ((row_least - width) / 2.0).max(0.0);
                    (Some(page), ((left, width), (p.top, p.height)))
                } else {
                    (None, spread_stretches(shown_size(&doc.pages, &old_pixels)))
                };
                let fraction = (
                    zoom::fraction_at(hadjustment.value(), before.0, h),
                    zoom::fraction_at(vadjustment.value(), before.1, v),
                );
                (page, fraction, after)
            });

            // Which page part is at the window's top, before the sizes change.
            let anchor = match self.jump.get() {
                Some((page, _)) => (page.min(count.saturating_sub(1)), None),
                None => {
                    let y = vadjustment.value();
                    let spans: Vec<(f64, f64)> =
                        doc.pages.iter().map(|p| (p.top, p.height)).collect();
                    let page = page_at(&spans, y);
                    let fraction = doc
                        .pages
                        .get(page)
                        .map_or(0.0, |p| ((y - p.top) / p.height.max(1.0)).clamp(0.0, 1.0));
                    (page, Some(fraction))
                }
            };

            let per_point = PX_PER_POINT * factor;
            let mut top = f64::from(GAP);
            for row in self.rows.borrow().iter() {
                row.set_size_request(row_least as i32, -1);
                row.set_halign(if mode == ViewMode::Scroll {
                    gtk::Align::Start
                } else {
                    gtk::Align::Center
                });
            }
            // A page takes as many pixels on screen as the engine draws it with (it rounds up):
            // its picture is then shown pixel for pixel, never stretched by one pixel, which
            // blurs it (and with GTK's cairo renderer blurs it differently from frame to frame).
            let pixels =
                |pt: f64| f64::from(pdfcraft_render::device_pixels(pt as f32, per_point as f32));
            for page in &mut doc.pages {
                page.overlay.set_hexpand(mode == ViewMode::Scroll);
                let width = pixels(page.width_pt);
                let height = pixels(page.height_pt);
                page.sizer.set_size_request(width as i32, height as i32);
                page.top = top;
                page.height = height;
                top += height + f64::from(GAP);
            }
            let row_shown = match mode {
                ViewMode::Scroll => None,
                ViewMode::Single => Some(current),
                ViewMode::Double => Some(current / 2),
            };
            for (i, row) in self.rows.borrow().iter().enumerate() {
                row.set_visible(row_shown.is_none_or(|r| r == i));
            }
            self.column.set_valign(match mode {
                ViewMode::Scroll => gtk::Align::Start,
                _ => gtk::Align::Center,
            });
            match hand_spot {
                // The spot under the pointer goes where the pointer is now.
                Some((page, fraction, after)) => {
                    self.hand_zoom.held.set(Some(zoom::Held {
                        page,
                        fraction,
                        at: after,
                    }));
                    let (new_h, new_v, size) = match page {
                        Some(page) => {
                            let p = &doc.pages[page];
                            let width = pixels(p.width_pt);
                            let left = gap + ((row_least - width) / 2.0).max(0.0);
                            let widest = doc
                                .pages
                                .iter()
                                .map(|p| pixels(p.width_pt))
                                .fold(0.0, f64::max);
                            (
                                (left, width),
                                (p.top, p.height),
                                (row_least.max(widest) + 2.0 * gap, top),
                            )
                        }
                        None => {
                            let size = shown_size(&doc.pages, &pixels);
                            let (h, v) = spread_stretches(size);
                            (h, v, (size.0 + 2.0 * gap, size.1 + 2.0 * gap))
                        }
                    };
                    let h = zoom::scroll_for(fraction.0, after.0, new_h);
                    let v = zoom::scroll_for(fraction.1, after.1, new_v);
                    Some((v, size.1, Some((h, size.0))))
                }
                None => (mode == ViewMode::Scroll && count > 0).then(|| {
                    let (page, fraction) = anchor;
                    let p = &doc.pages[page];
                    let value = match fraction {
                        Some(fraction) => p.top + fraction * p.height,
                        None => p.top - f64::from(GAP),
                    };
                    (value, top, None)
                }),
            }
        };
        if let Some((value, height, sideways)) = target {
            // The column gets its new size only at the next drawing; telling the scroll bars
            // now lets the position be set at once.
            let height = height + f64::from(self.bottom_inset.get());
            vadjustment.set_upper(height.max(vadjustment.page_size()));
            self.scroll_to(value);
            if let Some((value, width)) = sideways {
                hadjustment.set_upper(width.max(hadjustment.page_size()));
                let most = (hadjustment.upper() - hadjustment.page_size()).max(0.0);
                hadjustment.set_value(value.clamp(0.0, most));
            }
        }
        self.fit_cursor_layer();
        self.request_pages();
        self.tell_view();
    }

    /// While typing, the cursor layer covers only a band of the page around the paragraph (two
    /// lines more above and below): a key then makes GTK draw that band again, not the whole
    /// page. Otherwise (a picture selected, or the paragraph's letters not known yet) it covers
    /// the page.
    fn fit_cursor_layer(&self) {
        let _t = trace::timed("fit_cursor_layer");
        let band = self.edit.borrow().as_ref().and_then(|e| {
            let shown = e.shown.as_ref().map(|s| &s.placement);
            let letters = shown
                .into_iter()
                .chain(e.placement.as_ref())
                .flat_map(|p| p.letters.iter());
            let (mut top, mut bottom, mut em) = (f64::INFINITY, f64::NEG_INFINITY, 0.0_f64);
            for l in letters {
                top = top.min(l.rect[1]);
                bottom = bottom.max(l.rect[3]);
                em = em.max(l.rect[3] - l.rect[1]);
            }
            // The cursor can stand on an empty line far from any letter.
            if let Some([_, y0, _, y1]) = e.placement.as_ref().and_then(|p| p.caret(&e.draft)) {
                top = top.min(y0);
                bottom = bottom.max(y1);
            }
            let guard = self.doc.borrow();
            let page = guard.as_ref()?.pages.get(e.page)?;
            let per_point = page.height / page.height_pt;
            (top <= bottom && per_point > 0.0).then(|| {
                let top = ((top - 2.0 * em) * per_point).floor().max(0.0);
                let bottom = ((bottom + 2.0 * em) * per_point).ceil().min(page.height);
                (top as i32, (bottom - top).max(1.0) as i32)
            })
        });
        // Without a paragraph, the frame of the selected picture or shape is all that is drawn:
        // the layer is its box, so moving a picture redraws that and not a layer as large as
        // the page (which took most of every frame while a picture was dragged).
        let frame = if band.is_none() {
            self.frame_box()
        } else {
            None
        };
        let layer = &self.cursor_layer;
        match (band, frame) {
            (Some((top, height)), _) => {
                layer.set_halign(gtk::Align::Fill);
                layer.set_margin_start(0);
                layer.set_width_request(-1);
                layer.set_valign(gtk::Align::Start);
                layer.set_margin_top(top);
                layer.set_height_request(height);
            }
            (None, Some([left, top, width, height])) => {
                layer.set_halign(gtk::Align::Start);
                layer.set_margin_start(left);
                layer.set_width_request(width);
                layer.set_valign(gtk::Align::Start);
                layer.set_margin_top(top);
                layer.set_height_request(height);
            }
            (None, None) => {
                layer.set_halign(gtk::Align::Fill);
                layer.set_margin_start(0);
                layer.set_width_request(-1);
                layer.set_valign(gtk::Align::Fill);
                layer.set_margin_top(0);
                layer.set_height_request(-1);
            }
        }
    }

    /// The part of its page that the frame of the selected picture is drawn on (the frame, its
    /// handles and a little around them): left, top, width and height in the page's own pixels.
    /// `None` when none is selected.
    fn frame_box(&self) -> Option<[i32; 4]> {
        let (page, rect) = self
            .picture
            .borrow()
            .as_ref()
            .map(|s| (s.page, s.drag.as_ref().map_or(s.rect, |d| d.now)))?;
        let guard = self.doc.borrow();
        let p = guard.as_ref()?.pages.get(page)?;
        let per_point = p.height / p.height_pt;
        if per_point <= 0.0 {
            return None;
        }
        Some(frame_area(
            rect,
            per_point,
            p.width_pt * per_point,
            p.height,
        ))
    }

    /// The cursor layer is drawn again, in the place and size of what it shows now.
    fn redraw_cursor_layer(&self) {
        self.fit_cursor_layer();
        self.cursor_layer.queue_draw();
    }

    /// Scrolls the column to `value`; a page gone to stays the current page.
    fn scroll_to(&self, value: f64) {
        let adjustment = self.scroller.vadjustment();
        let value = value
            .min(adjustment.upper() - adjustment.page_size())
            .max(0.0);
        if let Some((page, _)) = self.jump.get() {
            self.jump.set(Some((page, value)));
        }
        adjustment.set_value(value);
    }

    /// The cursor layer: draws the cursor, and takes keys and typed text (through the input
    /// method, so dead keys, compose and other keyboards work).
    fn set_up_typing(&self) {
        let me = self.me.clone();
        self.cursor_layer.set_draw_func(move |area, cr, _, _| {
            if let Some(view) = me.upgrade() {
                view.draw_cursor(area, cr);
            }
        });
        self.im.set_client_widget(Some(&self.cursor_layer));
        let me = self.me.clone();
        self.im.connect_commit(move |_, text| {
            if let Some(view) = me.upgrade() {
                view.type_text(text);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_im_context(Some(&self.im));
        let me = self.me.clone();
        keys.connect_key_pressed(move |_, key, _, mods| match me.upgrade() {
            Some(view) => view.key(key, mods),
            None => glib::Propagation::Proceed,
        });
        self.cursor_layer.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let im = self.im.clone();
        focus.connect_enter(move |_| im.focus_in());
        let im = self.im.clone();
        focus.connect_leave(move |_| im.focus_out());
        self.cursor_layer.add_controller(focus);
    }

    fn key(&self, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        use gdk::Key;
        // Only a run of Up and Down presses keeps the x it aims for (a modifier key alone is
        // no press).
        let keeps_goal = matches!(
            key,
            Key::Up
                | Key::KP_Up
                | Key::Down
                | Key::KP_Down
                | Key::Page_Up
                | Key::KP_Page_Up
                | Key::Page_Down
                | Key::KP_Page_Down
                | Key::Shift_L
                | Key::Shift_R
                | Key::Control_L
                | Key::Control_R
                | Key::Alt_L
                | Key::Alt_R
        ) && !mods.contains(gdk::ModifierType::CONTROL_MASK);
        let vertical = matches!(key, Key::Up | Key::KP_Up | Key::Down | Key::KP_Down)
            && !mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK);
        let modifier = matches!(
            key,
            Key::Shift_L | Key::Shift_R | Key::Control_L | Key::Control_R | Key::Alt_L | Key::Alt_R
        );
        // Any other key comes after the Up and Down presses still waiting.
        if !vertical && !modifier {
            self.release_held_steps(true);
        }
        if !keeps_goal {
            self.goal_x.set(None);
            self.goal_wait.set(None);
        }
        // Escape puts the paint roller down, and does nothing else then.
        if key == Key::Escape && self.stop_painting() {
            return glib::Propagation::Stop;
        }
        if key == Key::Escape && self.cancel_shape_tool() {
            return glib::Propagation::Stop;
        }
        if self.object_key(key, mods) {
            return glib::Propagation::Stop;
        }
        // Escape leaves the text box tool when nothing is being typed.
        if key == Key::Escape && self.add_text_mode.get() && self.edit.borrow().is_none() {
            self.set_add_text_mode(false);
            self.changed();
            return glib::Propagation::Stop;
        }
        if self.edit.borrow().is_none() && self.span.borrow().is_some() {
            let plain =
                !mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK);
            let step = match key {
                Key::Left | Key::KP_Left => Some(Move::Left),
                Key::Right | Key::KP_Right => Some(Move::Right),
                Key::Up | Key::KP_Up => Some(Move::Up),
                Key::Down | Key::KP_Down => Some(Move::Down),
                Key::Home | Key::KP_Home => Some(Move::Home),
                Key::End | Key::KP_End => Some(Move::End),
                _ => None,
            };
            match (key, step) {
                (Key::Delete | Key::KP_Delete | Key::BackSpace, _) => {
                    self.replace_span("");
                    return glib::Propagation::Stop;
                }
                // With Shift the selection's end moves; without, the selection ends and the
                // cursor stands at its start or its end.
                (_, Some(step)) if plain => {
                    if mods.contains(gdk::ModifierType::SHIFT_MASK) {
                        self.move_span(step);
                    } else {
                        self.collapse_span(matches!(step, Move::Right | Move::Down | Move::End));
                    }
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        if self.edit.borrow().is_none() && self.picture.borrow().is_some() {
            match key {
                Key::Delete | Key::KP_Delete | Key::BackSpace => {
                    self.remove_picture();
                    return glib::Propagation::Stop;
                }
                Key::Escape => {
                    self.clear_picture();
                    self.changed();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        let control = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        // With a caret (or a selection), PageUp and PageDown take it a screen up or down; with
        // none they scroll the view as they always did.
        if !control
            && !alt
            && matches!(
                key,
                Key::Page_Up | Key::KP_Page_Up | Key::Page_Down | Key::KP_Page_Down
            )
            && (self.edit.borrow().is_some() || self.span.borrow().is_some())
        {
            self.page_step(shift, matches!(key, Key::Page_Down | Key::KP_Page_Down));
            return glib::Propagation::Stop;
        }
        if control && !alt {
            if !shift {
                match key.to_lower() {
                    Key::c => {
                        self.copy(false);
                        return glib::Propagation::Stop;
                    }
                    Key::x => {
                        self.copy(true);
                        return glib::Propagation::Stop;
                    }
                    Key::v => {
                        self.paste(false);
                        return glib::Propagation::Stop;
                    }
                    Key::a => {
                        self.select_all();
                        return glib::Propagation::Stop;
                    }
                    Key::BackSpace => {
                        self.change_draft(|d, _| d.delete_word_left());
                        return glib::Propagation::Stop;
                    }
                    Key::Delete | Key::KP_Delete => {
                        self.change_draft(|d, _| d.delete_word_right());
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            // Ctrl+Shift+V: the text alone, in the looks of where it goes.
            if shift && key.to_lower() == Key::v {
                self.paste(true);
                return glib::Propagation::Stop;
            }
            match key {
                Key::Left | Key::KP_Left => {
                    self.move_cursor(shift, |d, _| {
                        d.row_start = None;
                        d.word_left();
                    });
                    return glib::Propagation::Stop;
                }
                Key::Right | Key::KP_Right => {
                    self.move_cursor(shift, |d, _| {
                        d.row_start = None;
                        d.word_right();
                    });
                    return glib::Propagation::Stop;
                }
                Key::Home | Key::KP_Home => {
                    self.jump_caret(shift, Jump::Start);
                    return glib::Propagation::Stop;
                }
                Key::End | Key::KP_End => {
                    self.jump_caret(shift, Jump::End);
                    return glib::Propagation::Stop;
                }
                Key::Up | Key::KP_Up => {
                    self.jump_caret(shift, Jump::PreviousParagraph);
                    return glib::Propagation::Stop;
                }
                Key::Down | Key::KP_Down => {
                    self.jump_caret(shift, Jump::NextParagraph);
                    return glib::Propagation::Stop;
                }
                _ => return glib::Propagation::Proceed,
            }
        }
        if control || alt {
            return glib::Propagation::Proceed;
        }
        match key {
            // Escape changes nothing for the text: caret or selection stay, the keys go on
            // working (as in Google Docs).
            Key::Escape if self.edit.borrow().is_some() || self.span.borrow().is_some() => {}
            Key::Escape => self.stop_editing(),
            Key::BackSpace if self.swallow_owed_break() => {}
            Key::BackSpace if self.hang_backspace() => {}
            Key::BackSpace if self.empty_item_backspace() => {}
            Key::BackSpace if self.list_backspace() => {}
            Key::BackSpace if self.marker_backspace() => {}
            Key::BackSpace if self.join_paragraphs(false) => {}
            Key::Delete | Key::KP_Delete if self.join_paragraphs(true) => {}
            Key::BackSpace => {
                let was_marker = self
                    .edit
                    .borrow()
                    .as_ref()
                    .is_some_and(|e| e.draft.selection().is_none() && e.draft.in_list_marker());
                let sealed = self.seal_selection();
                self.change_draft(|d, _| d.backspace_smart());
                if sealed {
                    self.seal_step();
                }
                if self.leave_emptied_paragraph(false) {
                    let depth = self.doc.borrow().as_ref().map(|d| d.undo_maps.len());
                    self.owed_break.set(depth.zip(self.caret_place()));
                }
                if was_marker {
                    self.flush_draft();
                    let depth = self.doc.borrow().as_ref().map(|d| d.undo_maps.len());
                    self.list_step.set(depth.zip(self.caret_place()));
                }
            }
            Key::Delete | Key::KP_Delete => {
                let sealed = self.seal_selection();
                self.change_draft(|d, _| d.delete());
                if sealed {
                    self.seal_step();
                }
                self.leave_emptied_paragraph(false);
            }
            Key::Left | Key::KP_Left => self.step_cursor(shift, Move::Left),
            Key::Right | Key::KP_Right => self.step_cursor(shift, Move::Right),
            Key::Up | Key::KP_Up => self.step_vertically(shift, Move::Up),
            Key::Down | Key::KP_Down => self.step_vertically(shift, Move::Down),
            Key::Home | Key::KP_Home => self.step_cursor(shift, Move::Home),
            Key::End | Key::KP_End => self.step_cursor(shift, Move::End),
            Key::Return | Key::KP_Enter => {
                if shift {
                    self.change_draft(|d, _| {
                        d.insert_soft_newline();
                        true
                    });
                } else if !self.split_paragraph() {
                    // At the end of a heading the next paragraph is body text.
                    let body = self.body_look_after_heading();
                    self.next_body.set(None);
                    self.seal_step();
                    self.change_draft(|d, _| {
                        d.insert_newline();
                        true
                    });
                    if let Some((look, next)) = body {
                        let at = self.edit.borrow().as_ref().map(|e| (e.page, e.block));
                        self.next_body
                            .set(at.map(|(page, block)| (page, block, next)));
                        self.change_draft(|d, _| {
                            d.pending = Some(look);
                            false
                        });
                    }
                    self.seal_step();
                }
            }
            Key::Tab | Key::ISO_Left_Tab => {
                // Never let GTK move keyboard focus off the active text editor.
                let outdent = key == Key::ISO_Left_Tab || shift;
                self.change_draft(|d, _| d.tab(outdent));
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// Moves the cursor one step; with `select` (Shift), the selection grows or shrinks with
    /// it. Reaching the start or end of a paragraph smoothly steps into the adjacent paragraph
    /// (both when selecting and when moving the caret plainly, like MS Word).
    fn step_cursor(&self, select: bool, step: Move) {
        let vertical = matches!(step, Move::Up | Move::Down);
        let goal = if vertical { self.goal_here() } else { None };
        let can_cross = matches!(step, Move::Left | Move::Right | Move::Up | Move::Down)
            && self.edit.borrow().as_ref().is_some_and(|e| {
                // Keep plain movement inside a new text box that is still empty.
                if e.new_box.is_some() && e.applied.is_none() {
                    return false;
                }
                // Plain Left/Right with a selection collapses the selection inside the paragraph.
                if !select && e.draft.selection().is_some() {
                    return false;
                }
                let mut moved = e.draft.clone();
                let by_line = step_draft(&mut moved, e.placement.as_ref(), step, goal);
                if let Some(v) = by_line {
                    // Up and Down cross when they would only reach the paragraph's edge.
                    return !v.moved;
                }
                // A trailing space (not newline) at the paragraph end is no step.
                let trailing_space_end = !e.draft.text.ends_with('\n')
                    && step == Move::Right
                    && e.draft.cursor >= e.draft.text.trim_end().len();
                moved.cursor == e.draft.cursor || trailing_space_end
            });
        if can_cross {
            if select {
                if self.span_from_edit() {
                    self.move_span(step);
                    return;
                }
            } else if self.step_across_paragraph(step) {
                return;
            }
        }
        let aimed = Cell::new(None);
        self.move_cursor(select, |d, p| aimed.set(step_draft(d, p, step, goal)));
        self.remember_goal(aimed.get().and_then(|v| v.x));
    }

    /// Up or Down: a step as [`step_cursor`](Self::step_cursor) takes it, or, while the
    /// letters of the paragraph being typed into are not those of what it holds (just after
    /// typing), a step that waits for them. Without them a step could not tell the paragraph's
    /// rows: the caret went to the paragraph's start or end and lost its column.
    fn step_vertically(&self, select: bool, step: Move) {
        // The typing step ends first. Lines just typed with Enter become paragraphs of their
        // own then, and the caret's paragraph is another one, whose letters are not known yet:
        // the step was worked out in the paragraph as it was before and taken in the new one,
        // so Up after typing three lines put the caret at the start of the third.
        self.seal_step();
        if !self.letters_unknown() && self.held_steps.borrow().is_empty() {
            self.step_cursor(select, step);
            return;
        }
        self.held_steps.borrow_mut().push(Held::Step(select, step));
        // The letters are asked for; should they not come, the steps are taken anyway.
        let me = self.me.clone();
        glib::timeout_add_local_once(HELD_STEPS_WAIT, move || {
            if let Some(view) = me.upgrade() {
                view.release_held_steps(true);
            }
        });
        // The letters may be known already (the draft just went to the engine).
        self.release_held_steps(false);
    }

    /// Whether the letters of the paragraph being typed into are not (yet) those of what it
    /// holds.
    fn letters_unknown(&self) -> bool {
        self.edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.click.is_some() || !e.text_current || !e.draft.same_content(&e.good))
    }

    /// Takes the Up and Down presses that waited, and types what was typed after them, in
    /// order: as long as the letters are known, or with `all` every one of them (the wait
    /// is over, or another key came).
    fn release_held_steps(&self, all: bool) {
        // Text typed in a row goes in together: the first of it changes the draft, so the
        // letters are not known again until the engine has it.
        let mut typing = false;
        loop {
            let next = {
                let mut held = self.held_steps.borrow_mut();
                let Some(front) = held.first() else {
                    return;
                };
                let goes_on = typing && matches!(front, Held::Text(_));
                if !all && !goes_on && self.letters_unknown() {
                    return;
                }
                held.remove(0)
            };
            match next {
                // A step into a paragraph whose letters are not known yet sets the column the
                // caret goes to once they are (see `goal_wait`); what comes after waits.
                Held::Step(select, step) => {
                    typing = false;
                    self.step_cursor(select, step);
                }
                Held::Text(text) => {
                    typing = true;
                    self.type_now(&text);
                }
            }
        }
    }

    /// PageUp or PageDown with a caret: the caret goes about one screen up or down (one line
    /// at a time, so it keeps its column), and the view moves the same way.
    fn page_step(&self, select: bool, down: bool) {
        let adjustment = self.scroller.vadjustment();
        let screen = adjustment.page_size();
        let from = (adjustment.value(), self.caret_y());
        let step = if down { Move::Down } else { Move::Up };
        // The caret never moves by more than a screen's lines, whatever the page looks like.
        for n in 0..400 {
            let before = self.caret_place();
            self.step_cursor(select, step);
            let after = self.caret_place();
            if after == before {
                break;
            }
            match (from.1, self.caret_y()) {
                (Some(start), Some(now)) if (now - start).abs() >= screen * 0.9 => break,
                // Its place on screen is not known: a fixed number of lines.
                (None, _) if n >= 24 => break,
                _ => {}
            }
        }
        // The view follows by as much as the caret went, so the caret stays where it was on
        // screen (or, with no place to measure, comes into sight).
        if let (Some(start), Some(now)) = (from.1, self.caret_y()) {
            self.scroll_to(from.0 + now - start);
        }
    }

    /// The caret's top in the scrolling column's pixels (in the view of one page at a time, on
    /// its page).
    fn caret_y(&self) -> Option<f64> {
        let (page, top) = if let Some(span) = self.span.borrow().as_ref() {
            (span.head().page, span.head_box()?[1])
        } else {
            let edit = self.edit.borrow();
            let e = edit.as_ref()?;
            // Until the page's letters arrive, the paragraph's top will do.
            let caret = e.placement.as_ref().and_then(|p| p.caret(&e.draft));
            (e.page, caret.map_or(e.near_y, |c| c[1]))
        };
        let per_point = self.per_point(page)?;
        let column = match self.mode.get() {
            ViewMode::Scroll => self.doc.borrow().as_ref()?.pages.get(page)?.top,
            _ => 0.0,
        };
        Some(column + top * per_point)
    }

    /// The place of the caret, or of the end of the selection across paragraphs.
    fn caret_place(&self) -> Option<CaretPlace> {
        if let Some(span) = self.span.borrow().as_ref() {
            let head = span.head();
            return Some((head.page, head.block, head.at));
        }
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        Some((e.page, e.block, e.draft.cursor))
    }

    /// The x the Up and Down presses so far aim for, while the caret has not left the place the
    /// last of them put it at.
    fn goal_here(&self) -> Option<f64> {
        let (x, at) = self.goal_x.get()?;
        (self.caret_place() == Some(at)).then_some(x)
    }

    /// Remembers `x` as the x the next Up or Down aims for, for the caret where it is now.
    fn remember_goal(&self, x: Option<f64>) {
        self.goal_x.set(x.zip(self.caret_place()));
    }

    /// The Backspace that takes the break the caret just left an emptied paragraph over (see
    /// `owed_break`): nothing on the page changes. Gives whether it was one.
    fn swallow_owed_break(&self) -> bool {
        let Some((depth, place)) = self.owed_break.take() else {
            return false;
        };
        let now = self.doc.borrow().as_ref().map(|d| d.undo_maps.len());
        let selected = self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.draft.selection().is_some())
            || self.span.borrow().is_some();
        now == Some(depth) && self.caret_place() == Some(place) && !selected
    }

    /// Backspace at the start of a list item takes three steps (as in Google Docs): the first
    /// takes the bullet or number away and leaves the text where it was, in line with the other
    /// items' text; the second moves the text out to the body's left margin; the third (see
    /// `join_paragraphs`) joins it to the paragraph above. Each is an undo step of its own and the
    /// caret stays at the text's start. This does the first for an item with text, and the second;
    /// gives whether it did either.
    fn list_backspace(&self) -> bool {
        let here = self
            .doc
            .borrow()
            .as_ref()
            .map(|d| d.undo_maps.len())
            .zip(self.caret_place());
        let second = self.list_step.take().is_some_and(|step| Some(step) == here);
        let (page, block) = {
            let edit = self.edit.borrow();
            let Some(e) = edit.as_ref() else { return false };
            if e.new_box.is_some() || e.draft.selection().is_some() {
                return false;
            }
            if second {
                if e.draft.cursor != 0 || e.draft.text.contains('\n') {
                    return false;
                }
            } else if !e.draft.in_list_marker() || e.draft.list_item_with_text().is_none() {
                return false;
            }
            (e.page, e.block)
        };
        if second {
            return self.outdent_item(page, block);
        }
        // The text's distance from the marker's start: the item's hang.
        let hang = self.edit.borrow().as_ref().and_then(|e| {
            let d = &e.draft;
            let marker = d.text.find(|c: char| c != ' ')?;
            let text = Draft::list_prefix_len(&d.text)?;
            let after = text + d.text[text..].chars().next()?.len_utf8();
            let at = e.placement.as_ref()?;
            let marker_box = at.boxes(
                d,
                marker..marker + d.text[marker..].chars().next()?.len_utf8(),
            );
            let text_box = at.boxes(d, text..after);
            Some(text_box.first()?[0] - marker_box.first()?[0])
        });
        let Some(hang) = hang.filter(|h| *h > 0.5) else {
            return false;
        };
        self.seal_step();
        self.change_draft(|d, _| {
            d.backspace_smart();
            d.indent = Some(hang);
            true
        });
        self.reopen_at_start(page, block);
        true
    }

    /// Backspace at the start of an item whose bullet or number is a paragraph of its own on its
    /// left (a textbook's "1", a blank to fill in, then the text): the first of the three
    /// steps of `list_backspace`, as in Google Docs. The number goes and the text stays where it
    /// is; the next Backspace moves it out to the margin. Gives whether it did that.
    fn marker_backspace(&self) -> bool {
        let at_start = self.edit.borrow().as_ref().is_some_and(|e| {
            e.new_box.is_none() && e.draft.selection().is_none() && e.draft.cursor == 0
        });
        if !at_start {
            return false;
        }
        let Some(span) = self.edit_span() else {
            return false;
        };
        let here = span.head();
        let Some((page, marker)) = span.head_marker().filter(|(page, _)| *page == here.page) else {
            return false;
        };
        self.flush_draft();
        self.seal_step();
        let edit = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else {
                return false;
            };
            let edit = Edit::EditTextBlock {
                page,
                block: marker,
                text: String::new(),
                style: block_style(&[], ParagraphFormat::default(), None),
            };
            doc.with_room(&edit).unwrap_or(edit)
        };
        self.stop_editing();
        if !self.apply_pictures_edit(&[page], edit) {
            return true;
        }
        // The number was a paragraph before the item's text: the text now counts one lower.
        let block = here.block - usize::from(marker < here.block);
        self.reopen_at_start(page, block);
        true
    }

    /// Backspace in an item that has no text yet (its bullet or number and nothing after it), the
    /// first of three steps as in Google Docs: the bullet or number goes, and what is left is an
    /// empty line where the other items' text stands (the engine keeps it as the empty row that
    /// hangs, at the end of the item above); the items under it do not move, and the numbers of
    /// a numbered list under it count as if the item had left the list. The second (see
    /// `hang_backspace`) moves the caret out to the body's left margin; the third joins the
    /// line to the item above. One undo step each. Gives whether it did the first.
    fn empty_item_backspace(&self) -> bool {
        // A line end typed into the paragraph that is not a paragraph of its own yet: it is
        // made one before the item's marker goes.
        let unsettled = self.edit.borrow().as_ref().is_some_and(|e| {
            let d = &e.draft;
            d.selection().is_none()
                && d.text.rsplit_once('\n').is_some_and(|(_, last)| {
                    marker_only(last).is_some() && d.cursor >= d.text.len() - last.len()
                })
        });
        if unsettled {
            self.seal_step();
        }
        let (page, block, number, at) = {
            let edit = self.edit.borrow();
            let Some(e) = edit.as_ref() else { return false };
            let d = &e.draft;
            if e.new_box.is_some() || d.selection().is_some() || d.text.contains('\n') {
                return false;
            }
            let Some(number) = marker_only(&d.text) else {
                return false;
            };
            (e.page, e.block, number, d.cursor)
        };
        let parts = self.span_parts(page);
        let Some(mine) = parts.iter().find(|p| p.block == block).map(Part::bounds) else {
            return false;
        };
        // The paragraph just above it in the same stretch of the page's width: its end is where
        // the empty line goes.
        let Some(above) = parts
            .iter()
            .filter(|p| {
                let b = p.bounds();
                p.block != block
                    && b[3] <= mine[1] + 2.0
                    && mine[1] - b[3] < 40.0
                    && b[0] < mine[2]
                    && b[2] > mine[0]
            })
            .max_by(|a, b| a.bounds()[3].total_cmp(&b.bounds()[3]))
        else {
            return false;
        };
        let (above_block, above_text) = (above.block, above.draft.text.clone());
        let item_room = self.row_room(page, above_block, block);
        let mut edits = Vec::new();
        // The items of a numbered list under it count one less, each.
        if let Some(number) = number {
            let mut old = number;
            for (next, part) in (block + 1..).zip(parts.iter().filter(|p| p.block > block)) {
                old += 1;
                let Some(renumbered) = part
                    .draft
                    .renumbered(old - 1)
                    .filter(|_| part.block == next && part.draft.list_number() == Some(old))
                else {
                    break;
                };
                edits.push(Edit::EditTextBlock {
                    page,
                    block: part.block,
                    text: renumbered.text.clone(),
                    style: pdfcraft_engine::BlockStyle {
                        list_item: true,
                        ..block_style(&renumbered.ranges(), renumbered.paragraph_format(), None)
                    },
                });
            }
        }
        // The room of the item that goes is the room of the empty line that takes its place: the
        // paragraphs under it do not move.
        edits.push(Edit::EditTextBlock {
            page,
            block,
            text: String::new(),
            style: pdfcraft_engine::BlockStyle {
                push_below: false,
                ..block_style(&[], ParagraphFormat::default(), None)
            },
        });
        let text = format!("{above_text}\n");
        edits.push(Edit::EditTextBlock {
            page,
            block: above_block,
            text: text.clone(),
            style: pdfcraft_engine::BlockStyle {
                paragraphs: true,
                list_item: true,
                blank_hang: Some(true),
                // The room the item took, with the space above it, stays with the empty line that
                // takes its place: taking the line away gives it back.
                blank_gap: Some(item_room),
                rows_made: end_rows(&above_text) + 1,
                ..block_style(&[], ParagraphFormat::default(), None)
            },
        });
        self.flush_draft();
        self.stop_editing();
        let edit = Edit::Batch {
            label: "Remove bullet".into(),
            edits,
        };
        if !self.apply_pictures_edit(&[page], edit) {
            return true;
        }
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            let depth = doc.undo_maps.len();
            doc.caret_log.push(CaretStep {
                depth,
                page,
                block,
                before: Mark {
                    cursor: at,
                    anchor: None,
                },
                after: Mark {
                    cursor: text.len(),
                    anchor: None,
                },
                after_in: Some((page, above_block)),
            });
        }
        self.edit_block_at(
            Place {
                page,
                block: above_block,
                at: text.len(),
            },
            Vec::new(),
            None,
        );
        self.reveal_cursor();
        true
    }

    /// How far the last row of paragraph `above` of page `page` is from the first row of paragraph
    /// `below` below it, baseline to baseline, in points; 0 when the page does not say.
    fn row_room(&self, page: usize, above: usize, below: usize) -> f64 {
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return 0.0;
        };
        let (blocks, lines) = (d.text_blocks(page), d.text_lines(page));
        let baseline = |block: usize, last: bool| {
            let rows = &blocks.get(block)?.rows;
            let row = if last { rows.last()? } else { rows.first()? };
            row.iter()
                .filter_map(|i| lines.get(*i))
                .map(|l| l.baseline()[1])
                .reduce(f64::max)
        };
        match (baseline(above, true), baseline(below, false)) {
            (Some(a), Some(b)) if a > b => a - b,
            _ => 0.0,
        }
    }

    /// The second Backspace in an item that has no text (see `empty_item_backspace`), the caret on
    /// the empty line where the other items' text stands: the caret goes out to the body's left
    /// margin. Gives whether it was done.
    fn hang_backspace(&self) -> bool {
        let Some((page, block)) = self
            .edit
            .borrow()
            .as_ref()
            .filter(|e| e.new_box.is_none() && e.draft.on_hanging_row())
            .map(|e| (e.page, e.block))
        else {
            return false;
        };
        self.seal_step();
        self.change_draft(|d, _| {
            d.blank_hang = Some(false);
            true
        });
        self.flush_draft();
        let at = self
            .edit
            .borrow()
            .as_ref()
            .map_or(0, |e| e.draft.text.len());
        self.stop_editing();
        self.edit_block_at(Place { page, block, at }, Vec::new(), None);
        self.reveal_cursor();
        true
    }

    /// Text was typed on the empty line where the other items' text stands (see
    /// `empty_item_backspace`): it is a paragraph of its own now, moved to start at `start` (on
    /// the page, in points) where the other items' text starts. It is one undo step with the
    /// typing.
    fn indent_typed_line(&self, start: f64) {
        self.seal_step();
        let Some((page, block, at)) = self
            .edit
            .borrow()
            .as_ref()
            .filter(|e| e.new_box.is_none() && !e.draft.text.contains('\n'))
            .map(|e| (e.page, e.block, e.draft.cursor))
        else {
            return;
        };
        // Where the engine put the line: at the margin, or already under the text of an item
        // that hangs.
        let Some(left) = self
            .span_parts(page)
            .iter()
            .find(|p| p.block == block)
            .map(|p| p.bounds()[0])
        else {
            return;
        };
        let hang = start - left;
        if hang.abs() < 0.5 {
            return;
        }
        self.change_draft(|d, _| {
            d.indent = Some(hang);
            true
        });
        self.flush_draft();
        self.stop_editing();
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            doc.join_last();
        }
        self.edit_block_at(Place { page, block, at }, Vec::new(), None);
        self.reveal_cursor();
    }

    /// The second Backspace at an item's start: its text goes out to the body's left margin.
    /// Gives whether it was done or swallowed (`false`: there is nowhere further out to go, and
    /// the Backspace joins the paragraph to the one above).
    fn outdent_item(&self, page: usize, block: usize) -> bool {
        let empty = self
            .edit
            .borrow()
            .as_ref()
            .is_none_or(|e| e.draft.text.trim().is_empty());
        if empty {
            // An item with no text has nothing to move: the step is taken all the same.
            return true;
        }
        let parts = self.span_parts(page);
        let Some(mine) = parts.iter().find(|p| p.block == block).map(Part::bounds) else {
            return false;
        };
        let Some(margin) = self.body_margin(page, block) else {
            return false;
        };
        let text = self.edit.borrow().as_ref().map(|e| e.draft.text.clone());
        self.seal_step();
        self.change_draft(|d, _| {
            d.indent = Some(margin - mine[0]);
            true
        });
        self.flush_draft();
        // Out at the margin, right under the paragraph above, the engine may read the item as
        // that paragraph's next row, and what moved up under it (a list whose numbers are
        // paragraphs of their own) may now be counted before it: the item is found again by its
        // text, and the caret goes to where that text starts. Backspace there takes the line
        // break away, the join of the third step.
        let found = text.as_deref().and_then(|text| {
            self.span_parts(page)
                .iter()
                .filter_map(|p| {
                    let at = if p.draft.text == text {
                        0
                    } else {
                        p.draft.text.find(&format!("\n{text}"))? + 1
                    };
                    Some((p.block, at))
                })
                .min_by_key(|(b, _)| b.abs_diff(block))
        });
        let (block, at) = found.unwrap_or((block, 0));
        self.reopen_at(page, block, at);
        true
    }

    /// Where the body's left margin stands next to paragraph `block` of page `page`: the left
    /// edge of a paragraph of real text further left in the same stretch of the page's width, not
    /// far out to the left of it. The nearest such paragraph above it, else the leftmost: an
    /// exercise's letter ("e") hangs out left of the line over its list, and the list's text
    /// went out to the letter instead of to the line. `None` when there is none.
    fn body_margin(&self, page: usize, block: usize) -> Option<f64> {
        let parts = self.span_parts(page);
        let mine = parts.iter().find(|p| p.block == block).map(Part::bounds)?;
        let left: Vec<[f64; 4]> = parts
            .iter()
            .filter(|p| {
                let b = p.bounds();
                p.block != block
                    && b[0] < mine[2]
                    && b[2] > mine[0]
                    && b[0] < mine[0] - 1.0
                    && b[0] > mine[0] - 60.0
                    && p.draft.text.trim().chars().count() >= 12
            })
            .map(Part::bounds)
            .collect();
        // Bounds are y down: above it is a smaller y.
        left.iter()
            .filter(|b| b[3] <= mine[1] + 1.0)
            .max_by(|a, b| a[3].total_cmp(&b[3]))
            .or_else(|| left.iter().min_by(|a, b| a[0].total_cmp(&b[0])))
            .map(|b| b[0])
    }

    /// The edit of a paragraph that changed its place or looks as a step of its own is done: the
    /// caret goes to the paragraph's start, in a fresh view of it from the page (its indent is
    /// the page's own from now on), and Backspace there is the next step of the item.
    fn reopen_at_start(&self, page: usize, block: usize) {
        self.reopen_at(page, block, 0);
    }

    /// [`Self::reopen_at_start`], with the caret at byte `at` of the paragraph.
    fn reopen_at(&self, page: usize, block: usize, at: usize) {
        self.flush_draft();
        self.stop_editing();
        self.edit_block_at(Place { page, block, at }, Vec::new(), None);
        self.reveal_cursor();
        let depth = self.doc.borrow().as_ref().map(|d| d.undo_maps.len());
        self.list_step.set(depth.zip(self.caret_place()));
    }

    /// Backspace at a paragraph's start, or Delete at its end (nothing selected): the paragraph
    /// joins the one before it (or after it), as when the text between is selected and deleted.
    /// The caret stands where the two meet; each part keeps its own looks.
    /// Gives whether that was done (`false`: the caret is not at an edge, or no paragraph is
    /// there to join).
    fn join_paragraphs(&self, forward: bool) -> bool {
        let at_edge = self.edit.borrow().as_ref().is_some_and(|e| {
            e.new_box.is_none()
                && e.draft.selection().is_none()
                && if forward {
                    e.draft.cursor >= e.draft.text.len()
                } else {
                    // An item's bullet or number goes first (see `Draft::backspace_smart`).
                    e.draft.cursor == 0 && !e.draft.in_list_marker()
                }
        });
        if !at_edge {
            return false;
        }
        self.flush_draft();
        if !forward && self.leave_emptied_paragraph(true) {
            return true;
        }
        // Right after Enter split the paragraph, Backspace takes the split back.
        if !forward && let Some((depth, place)) = self.split_mark.take() {
            // Only moves of text between pages (steps that belong to the one before) may have
            // come after the split.
            let only_moves = self.doc.borrow().as_ref().is_some_and(|d| {
                d.undo_maps.len() >= depth && d.undo_joined.iter().skip(depth).all(|j| *j)
            });
            if only_moves && self.caret_place() == Some(place) {
                self.undo();
                return true;
            }
        }
        let Some(mut span) = self.edit_span() else {
            return false;
        };
        let count = self.page_count();
        let before = span.head();
        for page in span.pages_beside_head().into_iter().flatten() {
            if page < count && !span.has_page(page) {
                span.add_page(page, self.span_parts(page));
            }
        }
        span.move_head(if forward { Move::Right } else { Move::Left }, None);
        let after = span.head();
        if after.page == before.page && after.block == before.block {
            return false;
        }
        // Only the break between two paragraphs next to each other goes: where the step led to a
        // paragraph further away (or on the wrong side), all that lay between the two was taken
        // away as if selected. Then the key does nothing, as at the start of the document.
        if !span.next_to(before, after, forward) {
            eprintln!(
                "redsnout-editor: the paragraph to join is not next to this one (page {} paragraph {} to page {} paragraph {}); nothing is joined",
                before.page + 1,
                before.block,
                after.page + 1,
                after.block
            );
            return true;
        }
        self.seal_step();
        self.stop_editing();
        self.clear_picture();
        self.span.replace(Some(span));
        self.replace_span_from("", Some(before));
        true
    }

    /// All the text of a paragraph of the page was deleted: the engine takes the paragraph away,
    /// and the caret goes to the end of the paragraph before it (the last one of the page before,
    /// when it was the first of its page: a paragraph carried over from there), where typing and
    /// deleting go on. Without `always` that happens only for a paragraph at the start of a page;
    /// elsewhere the caret stays in the emptied paragraph until the next Backspace, as in Word.
    /// Gives whether the caret moved.
    fn leave_emptied_paragraph(&self, always: bool) -> bool {
        let emptied = self.edit.borrow().as_ref().and_then(|e| {
            (e.new_box.is_none() && e.draft.text.trim().is_empty() && !e.original.trim().is_empty())
                .then_some((e.page, e.near_y))
        });
        let Some((page, top)) = emptied else {
            return false;
        };
        self.flush_draft();
        let end = |p: &Part| Place {
            page: p.page,
            block: p.block,
            at: p.draft.text.trim_end().len(),
        };
        // The paragraph above where the emptied one stood (the paragraphs are not counted in
        // reading order), the last one of an earlier page when there is none on its own page.
        let reading = |parts: Vec<Part>| {
            let mut parts = parts;
            parts.sort_by(|a, b| {
                let (a, b) = (a.bounds(), b.bounds());
                (a[1], a[0])
                    .partial_cmp(&(b[1], b[0]))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            parts
        };
        let mut before = reading(self.span_parts(page))
            .iter()
            .rfind(|p| p.bounds()[1] < top - 4.0)
            .map(end);
        let on_page = before.is_some();
        for earlier in (0..page).rev() {
            if before.is_some() {
                break;
            }
            before = reading(self.span_parts(earlier)).last().map(end);
        }
        let Some(place) = before.filter(|_| always || !on_page) else {
            return false;
        };
        // Typing began where it did (see `Home`) also in the paragraph the caret goes to.
        let epoch = self.doc.borrow().as_ref().map(|d| d.epoch);
        let home = self
            .edit
            .borrow()
            .as_ref()
            .and_then(|e| e.home.clone())
            .filter(|h| Some(h.epoch) == epoch);
        self.stop_editing();
        self.edit_block_at(place, Vec::new(), None);
        if let (Some(h), Some(e)) = (home, self.edit.borrow_mut().as_mut())
            && let Some(doc) = self.doc.borrow().as_ref()
        {
            e.home = Some(Home {
                epoch: doc.epoch,
                ..h
            });
        }
        self.reveal_cursor();
        true
    }

    /// Enter at the end of a heading: the look of the body paragraph that goes with it, for the
    /// paragraph Enter starts (the one after the heading on its page, else the nearest one
    /// before it). `None` when the paragraph is no heading (its letters are not bolder or larger
    /// than the body paragraph's next to it) or the caret is not at its end, or the page has no
    /// body paragraph beside it.
    fn body_look_after_heading(&self) -> Option<(Format, pdfcraft_engine::NextBody)> {
        let (page, block, head) = {
            let edit = self.edit.borrow();
            let e = edit.as_ref()?;
            let d = &e.draft;
            if e.new_box.is_some()
                || d.selection().is_some()
                || d.text.contains('\n')
                || d.list_kind().is_some()
                || d.cursor < d.text.trim_end().len()
            {
                return None;
            }
            (e.page, e.block, d.dominant_format()?)
        };
        let parts = self.span_parts(page);
        // The heading's own box and font, as `span_parts` reads them (a heading at the head of
        // its column may count as furniture there).
        let (mine, my_family) = {
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
            let lines = d.text_lines(page);
            let blocks = d.text_blocks(page);
            let b = blocks.get(block)?;
            // A heading is a row or two: a paragraph of more rows is body text, whatever
            // smaller or lighter text stands near it.
            if b.rows.len() > 2 {
                return None;
            }
            let a = d.measurement_to_view(page, [b.rect[0], b.rect[1]]).ok()?;
            let c = d.measurement_to_view(page, [b.rect[2], b.rect[3]]).ok()?;
            let family = block_draft(b, &lines).2;
            (
                [
                    a[0].min(c[0]),
                    a[1].min(c[1]),
                    a[0].max(c[0]),
                    a[1].max(c[1]),
                ],
                family,
            )
        };
        let parts: Vec<Part> = parts.into_iter().filter(|p| p.block != block).collect();
        // Paragraphs in the same stretch of the page's width, those below nearest first, then
        // those above nearest first.
        let beside = |p: &Part| {
            let b = p.bounds();
            b[0] < mine[2] && b[2] > mine[0] && p.draft.text.trim().chars().count() >= 12
        };
        let mut below: Vec<&Part> = parts
            .iter()
            .filter(|p| beside(p) && p.bounds()[1] >= mine[3] - 2.0)
            .collect();
        below.sort_by(|a, b| a.bounds()[1].total_cmp(&b.bounds()[1]));
        let mut above: Vec<&Part> = parts
            .iter()
            .filter(|p| beside(p) && p.bounds()[3] <= mine[1] + 2.0)
            .collect();
        above.sort_by(|a, b| b.bounds()[3].total_cmp(&a.bounds()[3]));
        let heading_over = |body: &Format| (head.bold && !body.bold) || head.size > body.size + 0.5;
        let (mut look, family, model) =
            below
                .iter()
                .take(4)
                .chain(above.iter().take(4))
                .find_map(|p| {
                    let look = p.draft.dominant_format()?;
                    heading_over(&look).then_some((look, &p.family, p))
                })?;
        // Where the model's first row starts, from the left of its paragraph.
        let indent = {
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
            let lines = d.text_lines(page);
            let blocks = d.text_blocks(page);
            let b = blocks.get(model.block)?;
            let first = lines.get(*b.rows.first()?.first()?)?;
            (first.rect[0] - b.rect[0]).max(0.0)
        };
        // How far the heading's row is from the model's first, when the model is under it: the
        // distance the page has between a heading and its body, read now, before the room for
        // the new paragraph is made.
        let pitch = {
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id));
            d.and_then(|d| {
                let lines = d.text_lines(page);
                let blocks = d.text_blocks(page);
                let heading = lines.get(*blocks.get(block)?.rows.last()?.first()?)?;
                let body = lines.get(*blocks.get(model.block)?.rows.first()?.first()?)?;
                Some(heading.baseline()[1] - body.baseline()[1])
            })
            .filter(|p| *p > 0.0)
            .unwrap_or(0.0)
        };
        let next = pdfcraft_engine::NextBody {
            size: look.size,
            pitch,
            indent,
            align: self.page_alignment(page, model.block),
        };
        // A body font of another family than the heading's is named; the same family follows
        // from its weight and slant.
        if standard_family(family) != standard_family(&my_family) {
            look.family = Some(standard_family(family));
        }
        Some((look, next))
    }

    /// Enter in the middle of a paragraph (text on both sides of the caret, one line of text):
    /// the paragraph is split in two, and the caret stands at the start of the second one, which
    /// is a paragraph of the page like any other from then on (Backspace there joins them
    /// again). Gives whether that was done; if not, Enter goes on as a line end typed into the
    /// paragraph.
    fn split_paragraph(&self) -> bool {
        let splits = self.edit.borrow().as_ref().is_some_and(|e| {
            let d = &e.draft;
            e.new_box.is_none()
                && d.selection().is_none()
                && !d.text.contains('\n')
                && ((d.cursor > 0
                    && !d.text[..d.cursor].trim().is_empty()
                    && !d.text[d.cursor..].trim().is_empty())
                    // An item of a list with text: Enter makes the next item of the list.
                    || d.list_item_with_text().is_some())
        });
        if !splits {
            return false;
        }
        self.seal_step();
        self.change_draft(|d, _| {
            d.insert_newline();
            true
        });
        self.flush_draft();
        let Some((page, block, upper, rest)) = self.edit.borrow().as_ref().and_then(|e| {
            let (upper, rest) = e.good.text.split_once('\n')?;
            Some((
                e.page,
                e.block,
                upper.trim().to_owned(),
                rest.trim().to_owned(),
            ))
        }) else {
            return true;
        };
        // The caret goes behind the next item's bullet or number.
        let start = self
            .edit
            .borrow()
            .as_ref()
            .and_then(|e| {
                let (_, rest) = e.good.text.split_once('\n')?;
                Draft::list_prefix_len(rest)
            })
            .unwrap_or(0);
        // The second paragraph, as the page has it now. What moved to make room for it may be read
        // as fewer paragraphs than before, and the split one then has a lower number: the second
        // is the one right after the first half too. Not found, the typing went on in the wrong
        // paragraph and wrote the first half a second time.
        let parts = self.span_parts(page);
        let second = parts
            .iter()
            .filter(|p| p.block > block && p.draft.text.trim() == rest)
            .map(|p| p.block)
            .min()
            .or_else(|| {
                parts
                    .windows(2)
                    .find(|w| w[0].draft.text.trim() == upper && w[1].draft.text.trim() == rest)
                    .map(|w| w[1].block)
            });
        let Some(second) = second else {
            self.seal_step();
            return true;
        };
        self.stop_editing();
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            let depth = doc.undo_maps.len();
            if let Some(last) = doc.caret_log.last_mut().filter(|c| c.depth == depth) {
                last.after = Mark {
                    cursor: start,
                    anchor: None,
                };
                last.after_in = Some((page, second));
            }
        }
        self.renumber_below(page, second);
        self.edit_block_at(
            Place {
                page,
                block: second,
                at: start,
            },
            Vec::new(),
            None,
        );
        self.reveal_cursor();
        if start == 0 {
            let depth = self.doc.borrow().as_ref().map(|d| d.undo_maps.len());
            self.split_mark.set(depth.zip(self.caret_place()));
        }
        true
    }

    /// A step is sealed in a paragraph that already had a line end typed into it (Enter, a change
    /// of looks, a paste): the lines typed so far
    /// are paragraphs of the page now, and a draft that goes on from the first of them would
    /// write the later ones a second time. The caret, in the last line, moves into that line's
    /// own paragraph (the same step that Enter in a paragraph's middle ends with), and the new
    /// line end is typed there.
    fn settle_typed_lines(&self) {
        // The caret's line is the last with letters: the empty rows the paragraph ends with (a
        // line end typed at its end before) stay after it, and are not a line of their own.
        let last = self.edit.borrow().as_ref().and_then(|e| {
            let d = &e.draft;
            let start = d.text.get(..d.cursor)?.rfind('\n')? + 1;
            let end = d.text[d.cursor..]
                .find('\n')
                .map_or(d.text.len(), |i| d.cursor + i);
            let line = &d.text[start..end];
            let in_last = d.text[end..].trim().is_empty();
            (e.new_box.is_none() && d.selection().is_none() && in_last && !line.trim().is_empty())
                .then(|| {
                    (
                        e.page,
                        e.block,
                        line.trim().to_owned(),
                        line.trim_end().len().saturating_sub(d.cursor - start),
                    )
                })
        });
        let Some((page, block, last, from_end)) = last else {
            return;
        };
        self.flush_draft();
        let found = self
            .span_parts(page)
            .into_iter()
            .filter(|p| p.block > block && p.draft.text.trim() == last)
            .map(|p| (p.block, p.draft.text.trim_end().len()))
            .min();
        let Some((found, len)) = found else {
            return;
        };
        self.stop_editing();
        self.edit_block_at(
            Place {
                page,
                block: found,
                at: len.saturating_sub(from_end),
            },
            Vec::new(),
            None,
        );
        self.reveal_cursor();
    }

    /// A line end typed into a paragraph made the page read it as several, and the caret or the
    /// selection is in one of them (`settle_typed_lines` sees only to the last): the typing goes
    /// on in that one. A draft that went on from the first wrote all of them in the looks of the
    /// first alone: a list whose first row was left with nothing but its arrow, drawn in a font
    /// with no letters, lost its text's font and its places.
    fn settle_split_text(&self) {
        let ends = {
            let (edit, guard) = (self.edit.borrow(), self.doc.borrow());
            let (Some(e), Some(doc)) = (edit.as_ref(), guard.as_ref()) else {
                return;
            };
            let Some((text, ..)) = e
                .applied
                .as_ref()
                .filter(|_| e.new_box.is_none() && e.draft.pending.is_none())
            else {
                return;
            };
            if !text.contains('\n') {
                return;
            }
            let more = doc.split_into(e.page, e.block, text);
            if more == 0 {
                return;
            }
            let ends = (e.draft.cursor, e.draft.selection().and(e.draft.anchor));
            (e.page, e.block, more, e.near_y, e.draft.text.clone(), ends)
        };
        let (page, block, more, near_y, text, (cursor, anchor)) = ends;
        let found: Vec<refind::Found> = self
            .span_parts(page)
            .into_iter()
            .filter(|p| (block..=block + more).contains(&p.block))
            .map(|p| refind::Found {
                block: p.block,
                top: p.bounds()[1],
                text: p.draft.text,
            })
            .collect();
        let pages = [(page, found)];
        // A place the page has no letter beside (an empty row in between) is in none of them.
        let place = |at: usize| {
            refind::find(&pages, page, near_y, &text, at)
                .filter(|spot| spot.again.is_empty())
                .map(|spot| spot.place)
        };
        let Some(caret) = place(cursor) else { return };
        let from = match anchor.map(place) {
            None => None,
            Some(Some(from)) if from.block == caret.block => Some(from.at),
            Some(_) => return,
        };
        self.stop_editing();
        self.edit_block_at(caret, Vec::new(), None);
        if let Some(from) = from
            && let Some(e) = self.edit.borrow_mut().as_mut()
        {
            e.draft.put_caret(caret.at, Some(from));
        }
        self.reveal_cursor();
    }

    /// A numbered item was made above the paragraph `item` of `page`'s list: the items right
    /// under it, which still have the numbers they had, each count one up (one undo step of
    /// its own).
    fn renumber_below(&self, page: usize, item: usize) {
        let parts = self.span_parts(page);
        let Some(number) = parts
            .iter()
            .find(|p| p.block == item)
            .and_then(|p| p.draft.list_number())
        else {
            return;
        };
        let mut edits = Vec::new();
        for (next_block, part) in (item + 1..).zip(parts.iter().filter(|p| p.block > item)) {
            let old = number + (next_block - item - 1) as u32;
            if part.block != next_block || part.draft.list_number() != Some(old) {
                break;
            }
            let Some(next) = part.draft.renumbered(old + 1) else {
                break;
            };
            let edit = Edit::EditTextBlock {
                page,
                block: part.block,
                text: next.text.clone(),
                style: pdfcraft_engine::BlockStyle {
                    list_item: true,
                    ..block_style(&next.ranges(), next.paragraph_format(), None)
                },
            };
            edits.push(edit);
        }
        if edits.is_empty() {
            return;
        }
        // The lowest item first: each edit names its paragraph by its place on the page as it is
        // now, and an item that comes out as more or fewer paragraphs changes only the places
        // under it.
        edits.reverse();
        let edit = if edits.len() == 1 {
            edits.remove(0)
        } else {
            Edit::Batch {
                label: "Renumber list".into(),
                edits,
            }
        };
        self.apply_pictures_edit(&[page], edit);
    }

    /// Moves the plain caret out of the current paragraph into the adjacent paragraph on the
    /// page (or adjacent page), like MS Word.
    fn step_across_paragraph(&self, step: Move) -> bool {
        self.flush_draft();
        let Some(mut span) = self.edit_span() else {
            return false;
        };
        let goal = self.goal_here();
        let before = span.head();
        let count = self.page_count();
        for page in span.pages_beside_head().into_iter().flatten() {
            if page < count && !span.has_page(page) {
                span.add_page(page, self.span_parts(page));
            }
        }
        let aimed = span.move_head(step, goal);
        let after = span.head();
        if after.page == before.page && after.block == before.block {
            return false;
        }
        self.stop_editing();
        self.edit_block_at(after, Vec::new(), None);
        self.reveal_cursor();
        self.remember_goal(aimed);
        // Where the paragraph's letters were not known, the caret is at its edge for now.
        let unplaced = self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.placement.is_none());
        self.goal_wait.set(
            aimed
                .filter(|_| unplaced)
                .zip(self.caret_place())
                .filter(|_| matches!(step, Move::Up | Move::Down)),
        );
        true
    }

    /// Ctrl and Home, End, Up or Down: the caret (or, with `select`, the selection's end) jumps
    /// to the start or end of the whole document, or to a paragraph's start.
    fn jump_caret(&self, select: bool, jump: Jump) {
        let mut span = match self.span.take() {
            Some(span) => span,
            None => {
                self.flush_draft();
                match self.edit_span() {
                    Some(span) => span,
                    None => return,
                }
            }
        };
        let count = self.page_count();
        let reach = |from: usize, to: usize| -> Vec<usize> {
            if from <= to {
                (from..=to).collect()
            } else {
                (to..=from).rev().collect()
            }
        };
        let head = span.head().page;
        // The whole way when selecting (the pages between hold text that is selected too);
        // otherwise from the far end to the first page with text.
        let whole = select && matches!(jump, Jump::Start | Jump::End);
        let pages = match jump {
            Jump::Start if whole => reach(head, 0),
            Jump::End if whole => reach(head, count.saturating_sub(1)),
            Jump::Start => reach(0, head),
            Jump::End => reach(count.saturating_sub(1), head),
            Jump::PreviousParagraph | Jump::NextParagraph => {
                span.pages_beside_head().into_iter().flatten().collect()
            }
        };
        for page in pages.into_iter().filter(|p| *p < count) {
            if !span.has_page(page) {
                span.add_page(page, self.span_parts(page));
            }
            if matches!(jump, Jump::Start | Jump::End) && !whole && span.has_parts_on(page) {
                break;
            }
        }
        if !select {
            // Take the selection away: the caret goes to where the jump leads.
            span.collapse_head();
        }
        span.jump_head(jump);
        self.span_wanted.set(None);
        self.goal_x.set(None);
        self.goal_wait.set(None);
        let (first, last) = span.page_range();
        if select {
            self.stop_editing();
            self.clear_picture();
            self.show_span(span);
            self.span_moved(true);
        } else {
            let place = span.head();
            for page in first..=last {
                self.redraw_page_marks(page);
            }
            self.remove_cursor_layer();
            self.stop_editing();
            self.edit_block_at(place, Vec::new(), None);
            self.reveal_cursor();
        }
    }

    /// Moves the cursor; with `select`, the selection grows or shrinks with it, otherwise it
    /// ends.
    fn move_cursor(&self, select: bool, f: impl FnOnce(&mut Draft, Option<&Placement>)) {
        self.seal_step();
        if let Some(e) = self.edit.borrow_mut().as_mut() {
            e.writing = None;
            e.draft.clear_pending();
            let placement = e.placement.as_ref();
            if select {
                e.draft.extend(|d| f(d, placement));
            } else if e.draft.selection().is_some() {
                // Left and Right go to the selection's edge; the others move from the cursor.
                f(&mut e.draft, placement);
                e.draft.anchor = None;
            } else {
                f(&mut e.draft, placement);
            }
        }
        self.show_cursor_now();
        self.reveal_cursor();
        self.changed();
    }

    /// Scrolls the viewport so the active text cursor stays comfortably in view.
    fn reveal_cursor(&self) {
        let target = self.edit.borrow().as_ref().and_then(|e| {
            if let Some(caret) = e.placement.as_ref().and_then(|p| p.caret(&e.draft)) {
                Some((e.page, caret))
            } else if let Some(nb) = e.new_box
                && e.applied.is_none()
            {
                let [x, top, _, _] = nb.caret(e.before_cursor());
                Some((e.page, [x, top, x + 2.0, top + nb.size * 1.2]))
            } else {
                None
            }
        });
        if let Some((page, area)) = target {
            self.reveal_area(page, area);
            return;
        }
        // Where the caret stands in its paragraph is not known before the letters of its page
        // have come (a page far away, gone to with Ctrl+End or by Backspace into the page
        // before): the paragraph is brought into sight when none of it is, the letters of its
        // page are asked for then, and the caret itself is brought into sight when they come
        // (see `take_text`). The caret went there unseen, and so did what was typed next.
        let Some((page, block)) = self
            .edit
            .borrow()
            .as_ref()
            .filter(|e| e.new_box.is_none())
            .map(|e| (e.page, e.block))
        else {
            return;
        };
        let Some(rect) = self.block_view_rect(page, block) else {
            return;
        };
        let seen = self
            .visible_part(page)
            .is_some_and(|v| rect[0] < v[2] && rect[2] > v[0] && rect[1] < v[3] && rect[3] > v[1]);
        if !seen {
            let row = (rect[3] - rect[1]).min(20.0);
            self.reveal_area(page, [rect[0], rect[1], rect[0] + 1.0, rect[1] + row]);
        }
    }

    /// The box of paragraph `block` of page `page` as shown, in points, y down.
    fn block_view_rect(&self, page: usize, block: usize) -> Option<[f64; 4]> {
        let guard = self.doc.borrow();
        let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
        let blocks = d.text_blocks(page);
        let b = blocks.get(block)?;
        let a = d.measurement_to_view(page, [b.rect[0], b.rect[1]]).ok()?;
        let c = d.measurement_to_view(page, [b.rect[2], b.rect[3]]).ok()?;
        Some(pictures::normalized([a[0], a[1], c[0], c[1]]))
    }

    /// Copies the selected text to the clipboard as both HTML (rich formatting) and plain text,
    /// plus stores exact per-character formats in-app; with `cut`, also removes the selection.
    fn copy(&self, cut: bool) {
        if self.edit.borrow().is_none()
            && self.span.borrow().is_none()
            && self.copy_picked_picture(cut)
        {
            return;
        }
        let across = self
            .span
            .borrow()
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(Span::rich_text);
        if let Some((text, formats)) = across {
            self.store_clipboard(text, formats);
            if cut {
                self.replace_span("");
            }
            return;
        }
        let selected = self.edit.borrow().as_ref().and_then(|e| {
            let text = e.draft.selected_text()?.to_owned();
            let formats = e.draft.selected_formats()?;
            Some((text, formats))
        });
        let Some((text, formats)) = selected else {
            return;
        };
        self.store_clipboard(text, formats);
        if cut {
            self.seal_step();
            self.change_draft(|d, _| d.backspace());
            self.seal_step();
        }
    }

    fn store_clipboard(&self, text: String, formats: Vec<Format>) {
        self.picture_clip.replace(None);
        let html = build_clip_html(&text, &formats);
        self.rich_clip.replace(Some((text.clone(), formats)));
        let plain = gdk::ContentProvider::for_value(&text.to_value());
        let html_bytes = glib::Bytes::from_owned(html.into_bytes());
        let html_provider = gdk::ContentProvider::for_bytes("text/html", &html_bytes);
        let union = gdk::ContentProvider::new_union(&[html_provider, plain]);
        if self
            .cursor_layer
            .clipboard()
            .set_content(Some(&union))
            .is_err()
        {
            self.cursor_layer.clipboard().set_text(&text);
        }
    }

    /// Pastes a picture on the clipboard, one of this program's or one from another program, as
    /// a picture, unless text is being typed and the clipboard holds text as well. Gives whether
    /// the clipboard held a picture.
    fn paste_picture(&self, clipboard: &gdk::Clipboard) -> bool {
        let formats = clipboard.formats();
        let has_image = formats.contains_type(gdk::Texture::static_type());
        let has_text = formats.contains_type(String::static_type());
        if !has_image || (has_text && self.edit.borrow().is_some()) {
            return false;
        }
        if self.own_picture_on_clipboard() {
            self.paste_picked_picture();
        } else {
            let me = self.me.clone();
            clipboard.read_texture_async(None::<&gio::Cancellable>, move |result| {
                let (Some(view), Ok(Some(texture))) = (me.upgrade(), result) else {
                    return;
                };
                let png = texture.save_to_png_bytes();
                view.add_picture("pasted picture.png", png.to_vec());
            });
        }
        true
    }

    /// Pastes the clipboard's text at the cursor (in place of the selection), preserving `\n`
    /// line breaks and restoring rich formatting when pasting text copied within Redsnout Editor
    /// (unless `plain`: Ctrl+Shift+V pastes the text in the looks of where it goes).
    fn paste(&self, plain: bool) {
        let me = self.me.clone();
        let clipboard = self.cursor_layer.clipboard();
        if !plain && self.paste_picture(&clipboard) {
            return;
        }
        read_clipboard_text(&clipboard, move |raw| {
            let Some(view) = me.upgrade() else {
                return;
            };
            view.paste_text(&raw, plain);
        });
    }

    /// Pastes `raw` at the cursor, as [`Self::paste`] does with the clipboard's text.
    pub(crate) fn paste_text(&self, raw: &str, plain: bool) {
        let text = normalize_pasted_text(raw);
        if text.is_empty() {
            return;
        }
        if text.chars().count() > PASTE_LIMIT {
            self.notify(
                "This text is too long to paste at once. Paste at most 100,000 characters at a time.",
            );
            return;
        }
        let rich = self
            .rich_clip
            .borrow()
            .as_ref()
            .filter(|(clip_text, _)| !plain && *clip_text == text)
            .map(|(_, fmts)| fmts.clone());
        // A paste is a step of its own.
        self.seal_step();
        if let Some(formats) = rich
            && self.edit.borrow().is_some()
        {
            self.change_draft(|d, _| {
                d.insert_formatted(&text, &formats);
                true
            });
        } else {
            self.type_text(&text);
        }
        self.seal_step();
    }

    /// Types `text` at the cursor, in place of the selected text if there is any.
    fn type_text(&self, text: &str) {
        // Letters typed after Up or Down presses that still wait go where those take the caret:
        // they wait with them.
        if !self.held_steps.borrow().is_empty() {
            self.held_steps
                .borrow_mut()
                .push(Held::Text(text.to_owned()));
            self.changed();
            return;
        }
        // Letters typed right after a click, before the clicked paragraph's letters are known,
        // wait for them: the click becomes a caret place only then, and the letters went to the
        // start of the paragraph (a page of a large book just gone to).
        if self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.click.is_some())
        {
            self.held_steps
                .borrow_mut()
                .push(Held::Text(text.to_owned()));
            let me = self.me.clone();
            glib::timeout_add_local_once(HELD_CLICK_WAIT, move || {
                if let Some(view) = me.upgrade() {
                    view.release_held_steps(true);
                }
            });
            self.changed();
            return;
        }
        self.type_now(text);
    }

    /// Types `text` at the cursor now (see `type_text`).
    fn type_now(&self, text: &str) {
        if self.edit.borrow().is_none() && self.span.borrow().is_some() {
            self.replace_span(text);
        } else {
            // With a picture selected, such as one just placed, typing starts in the room under
            // it, or goes on where the cursor was when there is text there.
            if self.edit.borrow().is_none() && self.picture.borrow().is_some() {
                let typed_at = self.typed_at.borrow().clone();
                let started = self
                    .picture_place()
                    .is_some_and(|(page, _, foot)| self.type_in_free_room(page, foot));
                if !started
                    && let Some(t) = typed_at
                    && let Some(spot) = self.spot_of(t.page, t.near_y, &t.text, t.cursor)
                {
                    self.clear_picture();
                    self.edit_block_at(spot.place, Vec::new(), None);
                    self.change_draft(|d, _| {
                        d.insert(&spot.again);
                        true
                    });
                }
            }
            self.seal_selection();
            // On the empty line where an item's text would stand (its marker was taken away):
            // what is typed there stands in line with the other items' text.
            let hang = self.edit.borrow().as_ref().and_then(|e| {
                if e.new_box.is_some() {
                    return None;
                }
                // After the second Backspace it is a plain paragraph at the body's margin.
                if let Some(margin) = e.draft.margin_row() {
                    return Some(margin);
                }
                if !e.draft.on_hanging_row() {
                    return None;
                }
                let at = e.placement.as_ref()?;
                Some(at.letters.first()?.rect[0] + at.hang(&e.draft)?)
            });
            if hang.is_some()
                && let Some(e) = self.edit.borrow_mut().as_mut()
            {
                e.lines_apart = true;
            }
            self.change_draft(|d, _| {
                d.insert(text);
                true
            });
            if let Some(start) = hang {
                self.indent_typed_line(start);
            }
        }
    }

    /// Complete active style for the formatting bar: available whenever a text cursor is active
    /// (even with zero selection!) OR when text is selected across paragraphs.
    pub fn active_style(&self) -> Option<ActiveStyle> {
        match self.edit.borrow().as_ref() {
            Some(e) => Some(e.draft.active_style()),
            None => {
                let mut style = self.span.borrow().as_ref().and_then(Span::active_style)?;
                style.align = self.span_alignment();
                Some(style)
            }
        }
    }

    /// How the paragraphs selected across paragraphs are aligned, when all alike: the alignment
    /// button kept the left icon after such a selection was centred. Asked of the engine
    /// paragraph by paragraph, so only for a selection of a few (not Select All in a book).
    fn span_alignment(&self) -> Option<pdfcraft_engine::TextAlign> {
        /// The most paragraphs whose alignment is looked up.
        const MOST: usize = 30;
        let blocks = self.span.borrow().as_ref()?.selected_blocks();
        if blocks.is_empty() || blocks.len() > MOST {
            return None;
        }
        let aligns: Vec<_> = blocks
            .iter()
            .map(|(page, block)| {
                self.page_alignment(*page, *block)
                    .unwrap_or(pdfcraft_engine::TextAlign::Left)
            })
            .collect();
        let first = aligns[0];
        aligns.iter().all(|a| *a == first).then_some(first)
    }

    /// The name of the font of the text at the cursor or selected, as the formatting row shows
    /// it; `None` when there is no such text or it is in several fonts.
    pub fn font_name(&self, style: &ActiveStyle) -> Option<String> {
        if let Some(resource) = &style.resource {
            let fonts = self.page_fonts();
            let face = fonts.into_iter().find(|(r, _)| r == resource)?.1;
            return (!face.is_empty()).then(|| readable_font(&font_family(&face)));
        }
        if let Some(family) = style.family {
            return Some(family.label().to_owned());
        }
        if let Some(face) = self.face_at_caret() {
            return Some(readable_font(&font_family(&face)));
        }
        let name = match self.edit.borrow().as_ref() {
            Some(e) => e.family.clone(),
            None => self.span.borrow().as_ref()?.family()?.to_owned(),
        };
        (!name.is_empty()).then(|| readable_font(&name))
    }

    /// The font (`/BaseFont`) of the letter before the caret, or of the selection's first
    /// letter, in the paragraph being typed into, as the engine has it. `None` while the
    /// engine's paragraph is not the one being typed (letters typed a moment ago). The draft
    /// knows only the font of the paragraph's first run: the font box showed that one for the
    /// whole paragraph, and so kept showing a font chosen for one word when the caret or the
    /// text typed over a selection was in another.
    fn face_at_caret(&self) -> Option<String> {
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        if !e.draft.same_content(&e.good) {
            return None;
        }
        let (at, selected) = match e.draft.selection() {
            Some(range) => (range.start, true),
            None => (e.draft.cursor, false),
        };
        self.face_at(e.page, e.block, at, selected, Some(&e.draft.text))
    }

    /// The font (`/BaseFont`) at byte `at` of paragraph `block` of `page`: the letter after it
    /// when `selected`, else the one before it. `None` when the paragraph's text is not `typed`.
    fn face_at(
        &self,
        page: usize,
        block: usize,
        at: usize,
        selected: bool,
        typed: Option<&str>,
    ) -> Option<String> {
        let guard = self.doc.borrow();
        let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
        let lines = d.text_lines(page);
        let blocks = d.text_blocks(page);
        let b = blocks.get(block)?;
        let (text, _, _) = block_draft(b, &lines);
        if typed.is_some_and(|typed| typed != text) {
            return None;
        }
        let runs: Vec<(Range<usize>, String)> = b
            .spans
            .iter()
            .filter_map(|(range, line)| Some((range.clone(), lines.get(*line)?.base_font.clone())))
            .collect();
        let faces = crate::editing::looks_from_runs(&text, &b.editor_text, &runs);
        let index = text.get(..at).map_or(0, |before| before.chars().count());
        let index = if selected {
            index
        } else {
            index.saturating_sub(1)
        };
        faces
            .get(index)
            .or(faces.first())
            .filter(|face| !face.is_empty())
            .cloned()
    }

    /// Changes how the selected text (or pending caret style) looks (the formatting row), and
    /// gives the keyboard back to the text.
    pub fn format(&self, change: FormatChange) {
        self.format_keeping_focus(change);
        self.cursor_layer.grab_focus();
    }

    /// Like [`Self::format`], for a control the keyboard stays with (a number being typed).
    pub fn format_keeping_focus(&self, change: FormatChange) {
        if change.is_for_paragraphs() {
            self.settle_paragraphs();
        }
        if self.edit.borrow().is_none() && self.span.borrow().is_some() {
            self.format_span(change);
        } else if self.edit.borrow().is_some() {
            self.seal_step();
            let edge = self.wanted_left_edge(&change);
            if matches!(change, FormatChange::Indent) && self.indented_enough(edge) {
                return;
            }
            let outcome = self
                .edit
                .borrow_mut()
                .as_mut()
                .map_or(FormatOutcome::NoOp, |e| e.draft.format_or_pending(&change));
            match outcome {
                FormatOutcome::ChangedText => {
                    // A change of looks is no typing that "go home" may take back: it would
                    // undo the change itself once the looks count as the engine's own.
                    if let Some(e) = self.edit.borrow_mut().as_mut() {
                        e.home = None;
                    }
                    let edge = self.hold_indent(&change, edge);
                    self.change_draft(|_, _| true);
                    if let Some(edge) = edge {
                        self.keep_left_edge(edge);
                    }
                    self.seal_step();
                }
                FormatOutcome::ChangedPending => {
                    self.show_cursor_now();
                    self.changed();
                }
                FormatOutcome::NoOp => {}
            }
        }
    }

    /// Where the left edge of the paragraph being typed into belongs after `change`, when
    /// that is a change of its alignment or indent.
    fn wanted_left_edge(&self, change: &FormatChange) -> Option<f64> {
        let step = match change {
            FormatChange::Indent => INDENT_STEP_PT,
            FormatChange::Outdent => -INDENT_STEP_PT,
            FormatChange::Align(_) => 0.0,
            _ => return None,
        };
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        let edge = if e.draft.set_from_column() {
            e.left_edge
        } else {
            self.left_edge_of(e.page, e.block)
        };
        edge.map(|edge| edge + step)
    }

    /// Whether an indent to `edge` would leave the paragraph too little room for its text: the
    /// engine goes no farther, so the step is not made at all.
    fn indented_enough(&self, edge: Option<f64>) -> bool {
        let limit = || {
            let edit = self.edit.borrow();
            let e = edit.as_ref()?;
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
            let bottom = d.text_blocks(e.page).get(e.block)?.rect[1];
            let limit = d.indent_limit(e.page, e.block)?;
            Some(ViewMap::of(d, e.page)?.point([limit, bottom])[0])
        };
        edge.is_some_and(|edge| limit().is_some_and(|limit| edge > limit + 0.5))
    }

    /// Takes the indent into a change of alignment or indent just made in the draft. The
    /// engine places a centred or right-hand paragraph from the column's margins, so the whole
    /// indent goes with it each time; set to the left or justified, the paragraph is moved to
    /// `edge` (which this gives back) once the engine has placed it, should it stand elsewhere.
    /// `edge` is not known for a paragraph that was centred when it was opened.
    fn hold_indent(&self, change: &FormatChange, edge: Option<f64>) -> Option<f64> {
        let mut edit = self.edit.borrow_mut();
        let e = edit.as_mut()?;
        let aligned = match change {
            FormatChange::Indent => {
                e.held += INDENT_STEP_PT;
                false
            }
            FormatChange::Outdent => {
                e.held -= INDENT_STEP_PT;
                false
            }
            FormatChange::Align(_) => {
                e.draft.indent = None;
                true
            }
            _ => return None,
        };
        if e.draft.set_from_column() {
            if !aligned || e.held.abs() > 0.01 {
                e.draft.indent = Some(e.held);
            }
            e.left_edge = edge;
            None
        } else {
            e.left_edge = None;
            edge
        }
    }

    /// Moves the paragraph just given to the engine so that its left edge stands at `edge`.
    /// The step is not sealed yet: each new indent takes the place of the one just sent.
    fn keep_left_edge(&self, edge: f64) {
        // Twice at most is needed: the first time the engine may start counting the indent
        // from the margin instead of from where the paragraph stood.
        for _ in 0..3 {
            self.flush_draft();
            let now = self.edit.borrow().as_ref().and_then(|e| {
                // Not after the engine refused the draft.
                let landed = e.draft.same_content(&e.good);
                landed.then(|| self.left_edge_of(e.page, e.block)).flatten()
            });
            let Some(off) = now.map(|now| edge - now).filter(|off| off.abs() > 0.1) else {
                return;
            };
            // With the alignment said outright: left to itself the engine takes a short
            // paragraph near the middle of the page for a centred title and moves it only
            // half as far.
            self.change_draft(|d, _| {
                let align = d.align.or(d.shown_align);
                d.align = Some(align.unwrap_or(pdfcraft_engine::TextAlign::Left));
                d.indent = Some(d.indent.unwrap_or(0.0) + off);
                true
            });
        }
    }

    /// The left edge of paragraph `block` of page `index`, in points; `None` on a turned page,
    /// where an indent does not move text across the view.
    fn left_edge_of(&self, index: usize, block: usize) -> Option<f64> {
        let guard = self.doc.borrow();
        let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
        let rect = d.text_blocks(index).get(block)?.rect;
        let map = ViewMap::of(d, index)?;
        let a = map.point([rect[0], rect[1]]);
        let along = map.point([rect[0] + 1.0, rect[1]]);
        (along[0] - a[0] > 0.99).then_some(a[0])
    }

    /// Changes the draft text; the engine gets it once the keys waiting now are handled.
    fn change_draft(&self, f: impl FnOnce(&mut Draft, Option<&Placement>) -> bool) {
        self.span_wanted.set(None);
        let changed = match self.edit.borrow_mut().as_mut() {
            Some(e) => {
                let from = Mark {
                    cursor: e.draft.cursor,
                    anchor: e.draft.anchor,
                };
                // Should the engine refuse the change, the cursor goes back to where it is now: a
                // click or an arrow key since the last accepted draft moved it only in `draft`.
                if e.draft.same_content(&e.good) {
                    e.good.put_caret(from.cursor, from.anchor);
                }
                let changed = f(&mut e.draft, e.placement.as_ref());
                if changed {
                    e.writing = Some(e.draft.cursor);
                    e.step_from.get_or_insert(from);
                }
                changed
            }
            None => false,
        };
        if changed && !self.apply_queued.replace(true) {
            let me = self.me.clone();
            glib::idle_add_local_once(move || {
                if let Some(view) = me.upgrade() {
                    view.apply_draft();
                }
            });
        }
        if changed {
            // Once typing pauses, the page is filled from the next one.
            if let Some(old) = self.pull_pause.take() {
                old.remove();
            }
            let me = self.me.clone();
            let source = glib::timeout_add_local_once(TYPING_PAUSE, move || {
                if let Some(view) = me.upgrade() {
                    view.pull_pause.replace(None);
                    view.seal_step();
                    view.pull_on_pause();
                }
            });
            self.pull_pause.replace(Some(source));
        }
        self.show_cursor_now();
        self.reveal_cursor();
        self.changed();
    }

    /// Shows the cursor and restarts its blinking, so that it stays on for a full period after
    /// a key or a click (as in any text field).
    fn show_cursor_now(&self) {
        if self.blink.borrow().is_some() || self.blink_rests.get() {
            self.start_blink();
        }
        self.cursor_light.set(1.0);
        self.fit_cursor_layer();
        self.cursor_layer.queue_draw();
    }

    /// Hands the draft to the engine: takes back this visit's previous edit, then edits the
    /// paragraph with the new text. If the engine refuses, the last accepted draft comes back.
    /// Where the engine can (see `Session::content_job`), the work is done on another thread
    /// and the window goes on taking keys meanwhile; when it lands, the newest draft follows.
    fn apply_draft(&self) {
        self.give_draft(false);
    }

    /// When the draft is the paragraph's text as typing into it began, and what happened since
    /// is only that typing and the moves between pages it caused, takes all of it back at once,
    /// so the document is as it was (a pull from the next page does not put things where a push
    /// found them). Starts typing into the paragraph again. Gives whether it did.
    fn go_home(&self) -> bool {
        let (home, cursor) = {
            let mut edit = self.edit.borrow_mut();
            let guard = self.doc.borrow();
            let (Some(e), Some(doc)) = (edit.as_mut(), guard.as_ref()) else {
                return false;
            };
            let Some(home) = e.home.clone() else {
                return false;
            };
            // Another change of the document, or of the paragraph's looks, ends the way back.
            if e.new_box.is_some()
                || home.epoch != doc.epoch
                || !e.draft.ranges().is_empty()
                || e.draft.has_block_style_changes()
            {
                if !e.draft.ranges().is_empty() || e.draft.has_block_style_changes() {
                    e.home = None;
                }
                return false;
            }
            if e.draft.text != home.text
                || doc.undo_maps.len() <= home.depth
                || doc.undo_maps[home.depth..].iter().any(Option::is_some)
            {
                return false;
            }
            (home, e.draft.cursor)
        };
        {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else {
                return false;
            };
            while doc.undo_maps.len() > home.depth {
                if doc.undo().is_err() {
                    break;
                }
            }
            doc.discard_redo();
            let depth = doc.undo_maps.len();
            doc.caret_log.retain(|c| c.depth <= depth);
            for page in &mut doc.pages {
                page.drawn = false;
                page.boxes = None;
            }
        }
        self.pull_due.set(None);
        self.push_due.set(None);
        self.end_edit_keeping_picture();
        self.im.reset();
        self.remove_cursor_layer();
        self.edit_block_at(
            Place {
                page: home.page,
                block: home.block,
                at: cursor,
            },
            Vec::new(),
            None,
        );
        self.request_pages();
        self.changed();
        true
    }

    /// As `apply_draft`; with `now`, the engine edits at once on this thread (for a draft that
    /// must be in the document before anything else happens to it).
    fn give_draft(&self, now: bool) {
        let _t = trace::timed("give_draft");
        self.apply_queued.set(false);
        if self.job.borrow().is_some() {
            // The job's landing hands on the newest draft.
            return;
        }
        if !now && self.go_home() {
            return;
        }
        let outcome = {
            let mut edit = self.edit.borrow_mut();
            let mut guard = self.doc.borrow_mut();
            let (Some(e), Some(doc)) = (edit.as_mut(), guard.as_mut()) else {
                return;
            };
            if e.unsealed.is_some_and(|epoch| epoch != doc.epoch) {
                e.start_step(doc);
            }
            // A newly placed text box is nothing on the page until something is typed into it.
            if e.new_box.is_some() && e.draft.text.trim().is_empty() {
                if e.applied.is_none() {
                    return;
                }
                // All of its text was deleted again: the box is taken back.
                let landed = Landed {
                    new_step: false,
                    target: (
                        e.draft.text.clone(),
                        e.draft.ranges(),
                        e.draft.paragraph_format(),
                    ),
                    draft: e.draft.clone(),
                    untouched: true,
                };
                let result = doc.undo().map(|_| doc.discard_redo());
                // Without a placement the cursor is drawn at the empty box's corner.
                e.placement = None;
                e.shown = None;
                drop(guard);
                drop(edit);
                self.draft_landed(result, landed);
                return;
            }
            let target: AppliedDraft = (
                e.draft.text.clone(),
                e.draft.ranges(),
                e.draft.paragraph_format(),
            );
            let untouched = e.before.is_empty()
                && !e.fresh
                && e.rows_made == 0
                && e.lead_made == 0
                && target.0 == e.original
                && target.1.is_empty()
                && !e.draft.has_block_style_changes();
            let unchanged = match &e.applied {
                Some(applied) => *applied == target,
                None => untouched,
            };
            if unchanged {
                return;
            }
            let style = pdfcraft_engine::BlockStyle {
                paragraphs: e.paragraphs(&target.0),
                rows_made: e.rows_made,
                lead_made: e.lead_made,
                next_body: self
                    .next_body
                    .get()
                    .filter(|(page, block, _)| (*page, *block) == (e.page, e.block))
                    .map(|(_, _, next)| next),
                // A line that opens with a bullet or a number is a list item: it hangs.
                list_item: true,
                ..block_style(&target.1, target.2, e.box_width)
            };
            let edit = match e.new_box {
                // The box is made anew with each draft of its text, in place of the last one.
                Some(nb) => {
                    let Some(height) = doc.pages.get(e.page).map(|p| p.height_pt) else {
                        return;
                    };
                    Edit::CreateTextBlock {
                        page: e.page,
                        rect: view_to_display(nb.rect_view, height),
                        text: target.0.clone(),
                        style: pdfcraft_engine::BlockStyle {
                            family: Some((nb.family, false, false)),
                            size: Some(nb.size),
                            ..style
                        },
                    }
                }
                None => {
                    // A paragraph set to the right or centred in a box of its own width (the
                    // text area of a page written here): the engine lays the box out from where
                    // the paragraph's letters start, which is the box's left edge only while
                    // the text is set to the left. The box is moved back to the left margin.
                    let aligned = matches!(
                        style.align,
                        Some(
                            pdfcraft_engine::TextAlign::Right | pdfcraft_engine::TextAlign::Center
                        )
                    );
                    let offset = doc
                        .session
                        .get(doc.id)
                        .filter(|_| aligned && style.width.is_some() && style.offset.is_none())
                        .and_then(|d| {
                            let [_, _, _, left] = d.page_margins(e.page)?;
                            // This draft replaces the step's last one: the paragraph is laid
                            // out from where it was before the step.
                            let replaces = e.applied.is_some() && !e.fresh;
                            let was = e.step_left.get().filter(|_| replaces).or_else(|| {
                                let rect = d.text_blocks(e.page).get(e.block)?.rect;
                                let a = d.measurement_to_view(e.page, [rect[0], rect[1]]).ok()?;
                                let c = d.measurement_to_view(e.page, [rect[2], rect[3]]).ok()?;
                                Some(a[0].min(c[0]))
                            })?;
                            e.step_left.set(Some(was));
                            let dx = left - was;
                            (dx.abs() > 0.01).then_some([dx, 0.0])
                        });
                    Edit::EditTextBlock {
                        page: e.page,
                        block: e.block,
                        text: target.0.clone(),
                        style: pdfcraft_engine::BlockStyle {
                            offset: offset.or(style.offset),
                            ..style
                        },
                    }
                }
            };
            // The visit's previous draft is replaced by this one in one step (one undo step for
            // the whole visit); typed back to what the page had, the visit's edit is taken back.
            // Beside a picture the text makes room for, the paragraph keeps out from under it;
            // when the page has no room for that, the text is typed all the same, unless the
            // text flows around a picture there: its rows beside it would run into each other.
            let tries: Vec<Edit> = if untouched {
                Vec::new()
            } else {
                let tries = match (doc.with_room(&edit), doc.flows(&edit)) {
                    (Some(roomy), false) => vec![roomy, edit],
                    (Some(roomy), true) => vec![roomy],
                    (None, _) => vec![edit],
                };
                // After the edits the visit started with, as one step with them.
                tries
                    .into_iter()
                    .map(|typed| {
                        if e.before.is_empty() {
                            return typed;
                        }
                        let mut edits = e.before.clone();
                        edits.push(typed);
                        Edit::Batch {
                            label: "Edit text".into(),
                            edits,
                        }
                    })
                    .collect()
            };
            let replace = e.applied.is_some() && !e.fresh;
            e.unsealed = None;
            let job = if now {
                None
            } else {
                doc.keep_text(std::iter::once(e.page));
                doc.session.content_job(doc.id, tries.clone(), replace)
            };
            let landed = Landed {
                new_step: !replace,
                target,
                draft: e.draft.clone(),
                untouched,
            };
            if let Some(job) = job {
                trace::note("draft sent to the engine's thread");
                let done = self.send_job(job);
                self.job.replace(Some(Job {
                    done,
                    work: None,
                    tries,
                    replace,
                    landed,
                }));
                None
            } else {
                trace::note("draft edited on the window's own thread");
                let result = if untouched {
                    doc.undo().map(|_| doc.discard_redo())
                } else {
                    try_in_turn(doc, tries, replace)
                };
                Some((result, landed))
            }
        };
        match outcome {
            Some((result, landed)) => self.draft_landed(result, landed),
            None => {
                self.watch_job();
                self.changed();
            }
        }
    }

    /// Looks every millisecond whether the engine's work on a draft is done, and puts it in
    /// place when it is.
    fn watch_job(&self) {
        let me = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(1), move || {
            let Some(view) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let done = view.job.borrow_mut().as_mut().is_none_or(|j| {
                if j.work.is_some() {
                    return true;
                }
                match j.done.try_recv() {
                    Ok(work) => j.work = Some(work),
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => {}
                }
                true
            });
            if !done {
                return glib::ControlFlow::Continue;
            }
            // The picture of the draft before this one comes first (see `Editing::picture_due`).
            let picture_due = view.edit.borrow().as_ref().and_then(|e| e.picture_due);
            if picture_due.is_some_and(|due| Instant::now() < due) {
                return glib::ControlFlow::Continue;
            }
            if let Some(job) = view.job.take() {
                view.land(job);
                view.apply_draft();
            }
            glib::ControlFlow::Break
        });
    }

    /// Waits for the engine's work on a draft, if any, and puts it in place; then the newest
    /// draft goes to the engine at once. Anything else that changes the document comes after
    /// this, so no typed letter is lost and nothing happens out of order.
    /// Ends the typing step being made if text is selected (what is typed or deleted over a
    /// selection is a step of its own). Says whether it did.
    fn seal_selection(&self) -> bool {
        let selected = self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.draft.selection().is_some());
        if selected {
            self.seal_step();
        }
        selected
    }

    /// Ends the typing step being made: what is typed next is another undo step. The engine
    /// gets the draft first. Like Word, a run of typing is one step, and a line end, a paste, a
    /// deleted selection, a change of looks, a pause and a move of the caret each start another.
    fn seal_step(&self) {
        self.flush_draft();
        self.settle_typed_lines();
        self.settle_split_text();
        let adopt = {
            let mut edit = self.edit.borrow_mut();
            let guard = self.doc.borrow();
            let (Some(e), Some(doc)) = (
                edit.as_mut().filter(|e| e.applied.is_some()),
                guard.as_ref(),
            ) else {
                return;
            };
            // A paragraph that all its text was deleted from is gone from the engine's page, and
            // the paragraphs after it have moved up a number: what is typed next takes the place
            // of the emptied draft (the engine takes it back first), not of the paragraph that
            // has its number now.
            if e.new_box.is_none() && e.draft.text.trim().is_empty() {
                return;
            }
            if e.new_box.is_some() {
                e.step_from = None;
                Some((e.page, e.good.text.trim_end().to_owned(), e.near_y))
            } else {
                // The page reads the paragraph as several and the caret is in none of them (on
                // an empty row between two, see `settle_split_text`): what is typed next takes
                // the place of this step's draft, so it is made of the paragraph as it was, each
                // word in its own look. Made of the first of the several alone, it had only that
                // one's look.
                let split = e
                    .applied
                    .as_ref()
                    .is_some_and(|(text, ..)| doc.split_into(e.page, e.block, text) > 0);
                if split && !e.fresh {
                    e.unsealed = Some(doc.epoch);
                } else {
                    e.start_step(doc);
                }
                None
            }
        };
        // A text box made by typing is a paragraph of the page like any other from now on.
        if let Some((page, text, near_y)) = adopt {
            let block = self
                .span_parts(page)
                .into_iter()
                .filter(|p| p.draft.text.trim_end() == text)
                .min_by(|a, b| {
                    let (a, b) = (
                        (a.bounds()[1] - near_y).abs(),
                        (b.bounds()[1] - near_y).abs(),
                    );
                    a.total_cmp(&b)
                })
                .map(|p| p.block);
            if let (Some(block), Some(e)) = (block, self.edit.borrow_mut().as_mut()) {
                e.new_box = None;
                e.block = block;
                e.fresh = true;
                e.before.clear();
                e.rebase_on_engine();
            }
        }
    }

    fn flush_draft(&self) {
        if let Some(job) = self.job.take() {
            self.land(job);
        }
        self.give_draft(true);
    }

    /// Gives `job` to the thread that works out drafts (started the first time), and gives back
    /// where its work will come. One thread does them all, in turn: the engine keeps what it read
    /// of the page from one draft to the next on that thread.
    fn send_job(
        &self,
        job: pdfcraft_engine::ContentJob,
    ) -> mpsc::Receiver<pdfcraft_engine::ContentWork> {
        let (back, done) = mpsc::channel();
        let mut job = Some((job, back));
        for _ in 0..2 {
            let mut worker = self.worker.borrow_mut();
            let sender = worker.get_or_insert_with(|| {
                let (sender, jobs) = mpsc::channel::<(
                    pdfcraft_engine::ContentJob,
                    mpsc::Sender<pdfcraft_engine::ContentWork>,
                )>();
                std::thread::spawn(move || {
                    while let Ok((job, back)) = jobs.recv() {
                        let _t = trace::timed("engine thread: working out the draft");
                        let w = job.run();
                        let _ = back.send(w);
                    }
                });
                sender
            });
            match sender.send(job.take().expect("a job to send")) {
                Ok(()) => break,
                // The thread ended (a job failed unexpectedly): a new one takes it.
                Err(mpsc::SendError(back)) => {
                    job = Some(back);
                    *worker = None;
                }
            }
        }
        done
    }

    /// Puts the engine's work on a draft in place (waiting for it if it is not done yet).
    fn land(&self, job: Job) {
        let _t = trace::timed("land (put the engine's work in place)");
        let Job {
            done,
            work,
            tries,
            replace,
            landed,
        } = job;
        let work = work.map_or_else(|| done.recv(), Ok);
        let result = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let finished = match work {
                Ok(work) => doc.session.finish_content_job(doc.id, work),
                Err(_) => Err(pdfcraft_engine::EditError::Invalid(
                    "the edit failed unexpectedly; the document was not changed".into(),
                )),
            };
            match finished {
                Ok(JobDone::Applied(i)) => {
                    let edit = &tries[i];
                    if replace {
                        doc.replaced(rewritten_page(edit));
                    } else {
                        doc.applied(rewritten_page(edit), also_rewritten(edit), None);
                    }
                    if i > 0 {
                        eprintln!(
                            "redsnout-editor: the typed text could not make room for the picture"
                        );
                    }
                    Some(Ok(()))
                }
                Ok(JobDone::TakenBack) => {
                    doc.undone();
                    doc.discard_redo();
                    Some(Ok(()))
                }
                // The engine needs to do it itself: done below, with the newest draft.
                Ok(JobDone::Again) => None,
                Err(e) => Some(Err(e)),
            }
        };
        match result {
            Some(result) => self.draft_landed(result, landed),
            None => self.give_draft(true),
        }
    }

    /// The engine took a draft (`Ok`) or refused it; either way the page is drawn again and
    /// its text looked at.
    fn draft_landed(&self, result: Result<(), pdfcraft_engine::EditError>, landed: Landed) {
        let mut failure = None;
        let edited = {
            let mut edit = self.edit.borrow_mut();
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let page = match edit.as_mut() {
                Some(e) => {
                    match result {
                        Ok(()) => {
                            let mark = Mark {
                                cursor: landed.draft.cursor,
                                anchor: landed.draft.anchor,
                            };
                            let depth = doc.undo_maps.len();
                            if landed.untouched {
                                doc.caret_log.retain(|c| c.depth <= depth);
                            } else if landed.new_step {
                                e.fresh = false;
                                if let Some(before) = e.step_from.take() {
                                    doc.caret_log.push(CaretStep {
                                        depth,
                                        page: e.page,
                                        block: e.block,
                                        before,
                                        after: mark,
                                        after_in: None,
                                    });
                                }
                            } else if let Some(last) = doc.caret_log.last_mut()
                                && last.depth == depth
                            {
                                last.after = mark;
                            }
                            e.applied = (!landed.untouched).then_some(landed.target);
                            e.good = landed.draft;
                            if let Some(h) = e.home.as_mut() {
                                h.epoch = doc.epoch;
                            }
                        }
                        Err(err) => {
                            // The engine kept what it had: the last draft it accepted comes back.
                            failure = Some(err.to_string());
                            e.draft = e.good.clone();
                        }
                    }
                    e.text_wanted = true;
                    // The engine's text layer and picture of what it holds now are asked for.
                    e.text_current = false;
                    e.picture_current = false;
                    e.waiting = None;
                    e.page
                }
                None => return,
            };
            if let Some(p) = doc.pages.get_mut(page) {
                p.drawn = false;
                p.boxes = None;
            }
            // Its picture is asked for below when the page is on screen.
            let on_screen = self.shown(doc).contains(&page);
            if let Some(e) = edit.as_mut() {
                e.picture_due = on_screen.then(|| Instant::now() + PICTURE_WAIT);
            }
            page
        };
        self.page_edited(edited);
        if let Some(message) = failure {
            self.report(&message);
        } else if self.past_margin(edited) {
            // Typed past the page's margin: on to the next page now, not at the next pause. The
            // rows would otherwise run into the margin and off the page under the cursor.
            let me = self.me.clone();
            glib::idle_add_local_once(move || {
                if let Some(view) = me.upgrade() {
                    view.pull_on_pause();
                }
            });
        }
        self.request_pages();
        self.changed();
    }

    /// Whether the page keeps its margins and its text goes past them.
    fn past_margin(&self, page: usize) -> bool {
        self.doc.borrow().as_ref().is_some_and(|doc| {
            doc.session
                .get(doc.id)
                .is_some_and(|d| d.page_margins(page).is_some() && d.page_overflows(page))
        })
    }

    /// Page `index` and a point on it in the page's own pixels: the page's overlay and the
    /// point in page points (y down).
    fn page_point(&self, index: usize, x: f64, y: f64) -> Option<(gtk::Overlay, f64, f64)> {
        let (overlay, width_pt) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index).map(|p| (p.overlay.clone(), p.width_pt)))?;
        let per_point = f64::from(overlay.width()) / width_pt;
        (per_point > 0.0).then_some((overlay, x / per_point, y / per_point))
    }

    /// The pointer moved over page `index`: a text pointer over paragraphs, crosshair when
    /// placing a new text box, the normal one elsewhere.
    fn hover(&self, index: usize, x: f64, y: f64) {
        let _t = trace::timed("hover");
        let Some((overlay, px, py)) = self.page_point(index, x, y) else {
            return;
        };
        if self.add_text_mode.get() || self.shape_tool.get().is_some() {
            if overlay.cursor().and_then(|c| c.name()).as_deref() != Some("crosshair") {
                overlay.set_cursor_from_name(Some("crosshair"));
            }
            return;
        }
        if self.object_mode() {
            overlay.set_cursor_from_name(self.object_cursor(index, px, py));
            return;
        }
        if let Some(name) = self.picture_cursor(index, px, py) {
            overlay.set_cursor_from_name(Some(name));
            return;
        }
        if self.hover_link(&overlay, index, px, py) {
            return;
        }
        let on_text = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let Some(d) = doc.session.get(doc.id) else {
                return;
            };
            let height = doc.pages.get(index).map_or(0.0, |p| p.height_pt);
            let on_picture = added_pictures(d, index, height)
                .iter()
                .any(|(_, r)| px >= r[0] && px <= r[2] && py >= r[1] && py <= r[3]);
            let Ok([ux, uy]) = d.measurement_to_user(index, [px, py]) else {
                return;
            };
            let Some(page) = doc.pages.get_mut(index) else {
                return;
            };
            let boxes = page
                .boxes
                .get_or_insert_with(|| d.text_blocks(index).iter().map(|b| b.rect).collect());
            !on_picture && boxes.iter().any(|&rect| on_box(rect, ux, uy))
        };
        // On a page made in Redsnout Editor a click anywhere but on a picture puts the cursor in the text.
        let wanted = (on_text || (self.keeps_margins(index) && !self.picture_at(index, px, py)))
            .then_some("text");
        if overlay.cursor().and_then(|c| c.name()).as_deref() != wanted {
            overlay.set_cursor_from_name(wanted);
        }
    }

    /// A click on page `index` at (x, y) in the page's own pixels: places the cursor, or with
    /// `presses == 2` selects the word there, `presses == 3` selects the entire paragraph, or
    /// with `shift` selects up to there.
    fn click(&self, index: usize, x: f64, y: f64, presses: i32, shift: bool) {
        let _t = trace::timed("click handler");
        let Some((_, px, py)) = self.page_point(index, x, y) else {
            return;
        };
        let word = presses == 2;
        // A click puts the caret somewhere else: Up and Down presses still waiting are moot.
        // Letters still waiting go in where they were typed: dropped here, they were lost.
        self.held_steps
            .borrow_mut()
            .retain(|h| matches!(h, Held::Text(_)));
        self.release_held_steps(true);
        self.seal_step();
        self.span_wanted.set(None);
        self.goal_x.set(None);
        self.goal_wait.set(None);
        self.blank_press.set(None);
        let beside = self.beside.replace(false);

        if self.shape_tool.get().is_some() {
            self.press_shape(index, px, py);
            return;
        }

        if self.object_mode() {
            self.press_object(index, px, py, presses, shift);
            return;
        }

        // Add Text Box tool mode: begin drawing a new text box (finished on drag end / click release).
        if self.add_text_mode.get() {
            self.text_box_drag.set(Some((index, px, py, px, py)));
            self.redraw_page_marks(index);
            return;
        }

        // On the selected picture: a drag moves or resizes it.
        if self.press_picture(index, px, py) {
            return;
        }

        // Text is selected across paragraphs: Shift moves its end, a plain click ends it.
        if self.span.borrow().is_some() {
            if shift && self.drag_span(index, px, py) {
                return;
            }
            self.clear_picture();
        }

        // Inside the paragraph being edited: move the cursor.
        let inside = self.edit.borrow().as_ref().is_some_and(|e| {
            e.page == index
                && (e.placement.as_ref().is_some_and(|p| p.contains(px, py))
                    || e.new_box.is_some_and(|nb| {
                        e.applied.is_none()
                            && px >= nb.rect_view[0] - 8.0
                            && px <= nb.rect_view[2] + 8.0
                            && py >= nb.rect_view[1] - 8.0
                            && py <= nb.rect_view[3] + 8.0
                    }))
        });
        // All the text of the page is the one being typed: a click anywhere beside it, but not
        // on a picture, goes to the place in it nearest the click.
        let inside = inside
            || (self.edit.borrow().as_ref().is_some_and(|e| {
                e.page == index && e.new_box.is_some_and(|nb| nb.kind == BoxKind::Page)
            }) && !self.picture_at(index, px, py));
        // An added picture the text goes around is no part of the text: a click picks it.
        let inside = inside && self.added_picture_at(index, px, py).is_none();
        if inside {
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                e.writing = None;
                e.draft.clear_pending();
                if presses >= 3 {
                    e.draft.select_all();
                } else if let Some(p) = e.placement.as_ref()
                    && let Some((at, low)) = p.offset_near_or_end_row(&e.draft, px, py)
                {
                    e.draft.row_start = None;
                    if word {
                        e.draft.select_word(at);
                    } else if shift {
                        e.draft.extend(|d| d.cursor = at);
                    } else {
                        e.draft.anchor = None;
                        e.draft.cursor = at;
                        e.draft.row_start = low.then_some(at);
                    }
                }
            }
            self.cursor_layer.grab_focus();
            self.show_cursor_now();
            self.changed();
            return;
        }
        // Shift and a click on another paragraph: the selection runs on into it.
        if shift && self.drag_span(index, px, py) {
            return;
        }
        if presses >= 2 && !beside {
            // The second or third press of a multi-click on a paragraph that just opened: select
            // the word or paragraph once its letters are known.
            if let Some(e) = self.edit.borrow_mut().as_mut()
                && e.page == index
                && let Some(click) = e.click.as_mut()
            {
                click.2 = presses;
                return;
            }
        }

        self.stop_editing();
        // An added picture lies on top of the text: a click on it picks it, not the text under it.
        if self.pick_added_picture(index, px, py) {
            // The same press goes on to drag it: one press-drag picks and moves.
            self.press_picture(index, px, py);
            return;
        }
        let hit = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let Some(d) = doc.session.get(doc.id) else {
                return;
            };
            let Ok([ux, uy]) = d.measurement_to_user(index, [px, py]) else {
                return;
            };
            d.text_blocks(index)
                .iter()
                .position(|b| on_box(b.rect, ux, uy))
        };
        if let Some(block) = hit {
            self.open_paragraph(index, block, py, (px, py, presses));
            return;
        }
        // No paragraph here: a picture, or nothing. Nothing unselects the picture that was
        // selected; with none, or on a page made in Redsnout Editor, the cursor goes to the free room
        // there or the text beside, as in a word processor.
        let before = self.picture.borrow().is_some();
        self.pick_picture(index, px, py);
        if self.picture.borrow().is_some() {
            self.press_picture(index, px, py);
            return;
        }
        let ours = self.keeps_margins(index);
        if !before || ours {
            let reach = if ours { f64::INFINITY } else { CLICK_REACH };
            if self.type_in_free_room(index, py) || self.cursor_beside(index, px, py, reach) {
                self.beside.set(true);
                return;
            }
        }
        self.tell_uneditable(index, px, py);
        self.blank_press.set(Some((index, px, py)));
    }

    /// A click on page `index` at (px, py) points where no paragraph is: when there is text
    /// there all the same (one the engine can't edit, as in a font that doesn't say which
    /// letters it draws), says once per document that it can't be edited. Such a click did
    /// nothing at all, and the letters typed after it went nowhere. The page's letters are
    /// asked for; [`Self::take_probe_text`] looks at them.
    fn tell_uneditable(&self, index: usize, px: f64, py: f64) {
        let told = self
            .doc
            .borrow()
            .as_ref()
            .is_none_or(|doc| doc.uneditable_told.get());
        if told {
            return;
        }
        self.text_probe.set(Some((index, px, py)));
        self.request_pages();
    }

    /// The letters of a page clicked on where no paragraph is arrived (`None`: the engine could
    /// not read them): see [`Self::tell_uneditable`].
    fn take_probe_text(&self, page: usize, text: Option<&pdfcraft_render::PageText>) {
        let Some((index, px, py)) = self.text_probe.get().filter(|p| p.0 == page) else {
            return;
        };
        self.text_probe.set(None);
        let here = text.is_some_and(|t| {
            t.glyphs.iter().any(|g| {
                let [x0, y0, x1, y1] = g.rect.map(f64::from);
                on_box([x0, y0, x1, y1], px, py)
            })
        });
        // Clicked elsewhere since, or the caret is in a paragraph now: the click is old news.
        let moved_on = self.edit.borrow().is_some()
            || self.span.borrow().is_some()
            || self.blank_press.get() != Some((index, px, py));
        if !here || moved_on {
            return;
        }
        let told = self
            .doc
            .borrow()
            .as_ref()
            .is_none_or(|doc| doc.uneditable_told.replace(true));
        if !told {
            self.notify("The text here can't be edited.");
        }
    }

    /// Whether page `index` says which margins its text keeps to, as pages made in Redsnout Editor do.
    fn keeps_margins(&self, index: usize) -> bool {
        self.with_doc(|d| d.page_margins(index).is_some())
    }

    /// Whether a picture that a click selects is at (px, py) points on page `index`.
    fn picture_at(&self, index: usize, px: f64, py: f64) -> bool {
        self.picture_candidates(index)
            .iter()
            .any(|(_, r)| px >= r[0] && px <= r[2] && py >= r[1] && py <= r[3])
    }

    /// Puts the cursor in the text of page `index` nearest the point (px, py), which is on none,
    /// if there is text within `reach` points. Page numbers and running footers don't count.
    fn cursor_beside(&self, index: usize, px: f64, py: f64, reach: f64) -> bool {
        let parts = self.span_parts(index);
        let bounds: Vec<[f64; 4]> = parts.iter().map(Part::bounds).collect();
        let Some((i, away)) = nearest_box(&bounds, px, py) else {
            return false;
        };
        if away > reach {
            return false;
        }
        self.open_paragraph(index, parts[i].block, bounds[i][1], (px, py, 1));
        true
    }

    /// Whether page `index` has the last empty row of its paragraph `block` hang (an item whose
    /// bullet or number was taken away).
    fn page_hangs(&self, index: usize, block: usize) -> bool {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .and_then(|d| d.text_blocks(index).get(block).map(|b| b.blank_hang))
            .unwrap_or(false)
    }

    /// The body's left margin on page `index` for paragraph `block`, when it is a list item with
    /// an empty last row (only there it is needed).
    fn margin_of(&self, index: usize, block: usize, draft: &Draft) -> Option<f64> {
        if !draft.text.ends_with('\n') || Draft::list_prefix_len(&draft.text).is_none() {
            return None;
        }
        self.body_margin(index, block)
    }

    /// How page `index` sets its paragraph `block`, when it is not left-aligned.
    fn page_alignment(&self, index: usize, block: usize) -> Option<pdfcraft_engine::TextAlign> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        doc.session.get(doc.id)?.text_alignment(index, block)
    }

    /// How far Indent and Outdent have moved that paragraph so far, in points.
    fn page_indent(&self, index: usize, block: usize) -> f64 {
        let guard = self.doc.borrow();
        let doc = guard.as_ref().and_then(|doc| doc.session.get(doc.id));
        doc.map_or(0.0, |d| d.text_indent(index, block))
    }

    /// Starts typing into paragraph `block` of page `index`, which starts about `near_y` points
    /// down the page, with the cursor (or selection) where `click` says: a point and the number
    /// of presses.
    fn open_paragraph(&self, index: usize, block: usize, near_y: f64, click: (f64, f64, i32)) {
        self.note_page_foot(index);
        let kept_stash = self
            .kept_picture
            .take()
            .filter(|(at, ..)| self.reopening.get() && at.elapsed() < Duration::from_millis(300));
        let (overlay, (text, formats, family)) = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let (Some(d), Some(page)) = (doc.session.get(doc.id), doc.pages.get(index)) else {
                return;
            };
            let blocks = d.text_blocks(index);
            let Some(b) = blocks.get(block) else { return };
            (page.overlay.clone(), block_draft(b, &d.text_lines(index)))
        };
        self.clear_picture();
        let mut draft = Draft::new(text.clone(), formats);
        // How the page already sets the paragraph (centred, justified): what the buttons show.
        draft.shown_align = self.page_alignment(index, block);
        draft.page_hang = self.page_hangs(index, block);
        draft.body_margin = self.margin_of(index, block, &draft);
        let drawn = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index))
            .is_some_and(|p| p.drawn && p.picture.paintable().is_some());
        let text_for_home = text.clone();
        self.edit.replace(Some(Editing {
            page: index,
            block,
            new_box: None,
            box_width: None,
            rows_made: 0,
            lead_made: 0,
            original: text,
            writing: None,
            good: draft.clone(),
            draft,
            applied: None,
            before: Vec::new(),
            placement: None,
            letters: Vec::new(),
            near_y,
            text_wanted: true,
            click: Some(click),
            family,
            text_current: false,
            picture_current: drawn,
            waiting: None,
            shown: None,
            last_caret: Cell::new(None),
            step_left: Cell::new(None),
            picture_due: None,
            pull_tried: None,
            home: self.home_here(index, block, &text_for_home),
            fresh: false,
            unsealed: None,
            step_from: None,
            lines_apart: false,
            held: self.page_indent(index, block),
            left_edge: None,
        }));
        self.carry_picture(kept_stash, index);
        self.fit_cursor_layer();
        overlay.add_overlay(&self.cursor_layer);
        self.cursor_layer.grab_focus();
        self.start_blink();
        self.request_pages();
        self.changed();
    }

    /// The pointer was dragged to (x, y) on page `index`, in the page's own pixels: the
    /// selection runs from where the drag started to there.
    fn drag(&self, index: usize, x: f64, y: f64, shift: bool) {
        let _t = trace::timed("drag handler");
        let Some((overlay, px, py)) = self.page_point(index, x, y) else {
            return;
        };
        if self.drag_shape(index, px, py, shift) {
            return;
        }
        if let Some((page, x0, y0, _, _)) = self.text_box_drag.get()
            && page == index
        {
            self.text_box_drag.set(Some((page, x0, y0, px, py)));
            self.redraw_page_marks(page);
            return;
        }
        let pointer = overlay
            .compute_point(
                &self.scroller,
                &gtk::graphene::Point::new(x as f32, y as f32),
            )
            .map(|p| (f64::from(p.x()), f64::from(p.y())));
        if self.drag_object(px, py, shift) {
            return;
        }
        if self.drag_picture(index, px, py, pointer) {
            return;
        }
        // The pointer may have left the page the drag started on.
        let (page, qx, qy) = self.page_under_pointer(pointer).unwrap_or((index, px, py));
        // A drag that started on the blank part of a page selects text from the letter nearest
        // to where it started, as in a word processor.
        if let Some((from, x, y)) = self.blank_press.take()
            && self.span.borrow().is_none()
            && self.edit.borrow().is_none()
            && let Some(span) = Span::from_point(from, self.span_parts(from), x, y)
        {
            self.show_span(span);
        }
        if self.drag_span(page, qx, qy) {
            self.span_drag.set(true);
            self.drag_pointer.set(pointer);
            self.start_drag_scroll();
            return;
        }
        let moved = match self.edit.borrow_mut().as_mut() {
            Some(e) if e.page == index => match e.placement.as_ref() {
                Some(p) => match p.offset_near(&e.draft, px, py) {
                    Some(at) => {
                        e.draft.extend(|d| d.cursor = at);
                        true
                    }
                    None => false,
                },
                None => false,
            },
            _ => false,
        };
        if moved {
            self.show_cursor_now();
            self.changed();
        }
    }

    /// The pointer is at (px, py) points on page `index`, during a drag or with Shift held at a
    /// click. Text selected across paragraphs then ends there. Or, when the point is on another
    /// paragraph than the one being typed into, the selection goes on across paragraphs: from
    /// where it started in that one to the point. Gives whether either was so.
    fn drag_span(&self, index: usize, px: f64, py: f64) -> bool {
        if self.span.borrow().is_some() {
            self.span_point(index, px, py);
            return true;
        }
        self.span_wanted.set(None);
        // Only when the letters known are those of the paragraph as it is now. Until then the
        // point is kept, and what was typed goes to the engine at once (see `take_text`).
        let stale = self.job.borrow().is_some()
            || self.edit.borrow().as_ref().is_some_and(|e| {
                e.click.is_some() || !e.text_current || !e.draft.same_content(&e.good)
            });
        if stale {
            let outside = self.edit.borrow().as_ref().is_some_and(|e| {
                e.page != index || e.placement.as_ref().is_none_or(|p| !p.contains(px, py))
            });
            if outside {
                let typed = self.job.borrow().is_some()
                    || self
                        .edit
                        .borrow()
                        .as_ref()
                        .is_some_and(|e| !e.draft.same_content(&e.good));
                if typed {
                    self.flush_draft();
                }
                self.span_wanted.set(Some((index, px, py)));
            }
            return false;
        }
        let inside = self.edit.borrow().as_ref().is_none_or(|e| {
            e.page == index && e.placement.as_ref().is_none_or(|p| p.contains(px, py))
        });
        if inside {
            return false;
        }
        let Some(mut span) = self.edit_span() else {
            return false;
        };
        self.load_span_pages(&mut span, index);
        // The pointer has to be on a paragraph, not just outside the one typed into.
        if !span.on_part(index, px, py) {
            return false;
        }
        self.stop_editing();
        self.clear_picture();
        self.show_span(span);
        self.span_point(index, px, py);
        true
    }

    /// The selection of the paragraph being typed into (or its cursor, as an empty selection)
    /// as one that can run on into other paragraphs. The engine must hold what was typed.
    fn edit_span(&self) -> Option<Span> {
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        let parts = self.span_parts(e.page);
        // The paragraph by its number; by its text when typing changed how they are counted.
        let same = |part: &&Part| part.draft.text == e.draft.text;
        let block = parts
            .iter()
            .filter(same)
            .find(|part| part.block == e.block)
            .or_else(|| parts.iter().find(same))?
            .block;
        let anchor = Place {
            page: e.page,
            block,
            at: e.draft.anchor.unwrap_or(e.draft.cursor),
        };
        let mut span = Span::new(parts, anchor)?;
        span.head_at(e.draft.cursor);
        if e.text_current && e.draft.same_content(&e.good) {
            span.set_letters(e.page, &e.letters);
        }
        Some(span)
    }

    /// Turns the selection of the paragraph being typed into (or its cursor) into one that can
    /// run on into other paragraphs. Gives whether that worked.
    fn span_from_edit(&self) -> bool {
        self.flush_draft();
        let Some(span) = self.edit_span() else {
            return false;
        };
        self.stop_editing();
        self.clear_picture();
        self.show_span(span);
        true
    }

    /// Gives `span` the paragraphs of the pages from those it has to page `to`.
    fn load_span_pages(&self, span: &mut Span, to: usize) {
        let (first, last) = span.page_range();
        for page in first.min(to)..=last.max(to) {
            if !span.has_page(page) {
                span.add_page(page, self.span_parts(page));
            }
        }
    }

    /// The paragraphs of page `index`, as the engine has them now.
    fn span_parts(&self, index: usize) -> Vec<Part> {
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return Vec::new();
        };
        let lines = d.text_lines(index);
        // A page number or a running footer is no part of the text: a selection passes over it.
        let fixed = d.page_furniture(index);
        let Some(map) = ViewMap::of(d, index) else {
            return Vec::new();
        };
        d.text_blocks(index)
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let (text, formats, family) = block_draft(b, &lines);
                if text.trim().is_empty() || fixed.contains(&i) {
                    return None;
                }
                let a = map.point([b.rect[0], b.rect[1]]);
                let c = map.point([b.rect[2], b.rect[3]]);
                let draft = Draft::new(text, formats);
                let bounds = [a[0], a[1], c[0], c[1]];
                Some(Part::new(index, i, draft, family, bounds))
            })
            .collect()
    }

    /// Text is now selected across paragraphs: its highlight is drawn and the keys come to it.
    fn show_span(&self, span: Span) {
        self.span.replace(Some(span));
        self.span_moved(false);
    }

    /// The text selected across paragraphs changed: it is drawn again, and the keys go to the
    /// page it ends on. With `reveal`, the view also moves so that its end is in sight.
    fn span_moved(&self, reveal: bool) {
        let Some((head, area, (first, last))) = self
            .span
            .borrow()
            .as_ref()
            .map(|s| (s.head(), s.head_box(), s.page_range()))
        else {
            return;
        };
        let overlay = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(head.page).map(|p| p.overlay.clone()));
        if let Some(overlay) = overlay {
            let parent = self.cursor_layer.parent();
            if parent.as_ref() != Some(overlay.upcast_ref::<gtk::Widget>()) {
                self.remove_cursor_layer();
                self.fit_cursor_layer();
                overlay.add_overlay(&self.cursor_layer);
            }
        }
        if reveal && let Some(area) = area {
            self.reveal_area(head.page, area);
        }
        self.cursor_layer.grab_focus();
        for page in first..=last {
            self.redraw_page_marks(page);
        }
        self.request_pages();
        self.changed();
    }

    /// The text selected across paragraphs now ends at the point (px, py) of page `index`, or
    /// will once that page's letters are known.
    fn span_point(&self, index: usize, px: f64, py: f64) {
        let _t = trace::timed("span_point (selection across paragraphs)");
        let moved = {
            let mut guard = self.span.borrow_mut();
            let Some(span) = guard.as_mut() else { return };
            self.load_span_pages(span, index);
            span.point_to(index, px, py)
        };
        self.span_wanted.set((!moved).then_some((index, px, py)));
        self.span_moved(false);
    }

    /// Moves the end of the text selected across paragraphs one step (Shift and an arrow key).
    fn move_span(&self, step: Move) {
        {
            let count = self.page_count();
            let mut guard = self.span.borrow_mut();
            let Some(span) = guard.as_mut() else { return };
            for page in span.pages_beside_head().into_iter().flatten() {
                if page < count && !span.has_page(page) {
                    span.add_page(page, self.span_parts(page));
                }
            }
            let goal = matches!(step, Move::Up | Move::Down)
                .then(|| {
                    let head = span.head();
                    self.goal_x
                        .get()
                        .filter(|&(_, at)| at == (head.page, head.block, head.at))
                        .map(|g| g.0)
                })
                .flatten();
            let aimed = span.move_head(step, goal);
            let head = span.head();
            self.goal_x
                .set(aimed.map(|x| (x, (head.page, head.block, head.at))));
        }
        self.span_wanted.set(None);
        self.span_moved(true);
    }

    /// Ends the selection across paragraphs and puts the cursor at its start, or its end.
    fn collapse_span(&self, end: bool) {
        let Some(span) = self.span.take() else { return };
        self.span_wanted.set(None);
        let place = span.edge(end);
        let (first, last) = span.page_range();
        for page in first..=last {
            self.redraw_page_marks(page);
        }
        self.remove_cursor_layer();
        self.edit_block_at(place, Vec::new(), None);
    }

    /// Selects all the text of the document.
    pub fn select_all(&self) {
        if self.object_mode() {
            self.select_all_objects();
            return;
        }
        if !self.has_document() {
            return;
        }
        self.stop_editing();
        self.clear_picture();
        // The text of every page, like a drag from the first letter to the last.
        let seed = (0..self.page_count())
            .map(|p| (p, self.span_parts(p)))
            .find(|(_, parts)| !parts.is_empty());
        if let Some((page, parts)) = seed
            && let Some(mut span) = Span::all(page, parts)
        {
            for other in 0..self.page_count() {
                if !span.has_page(other) {
                    span.add_page(other, self.span_parts(other));
                }
            }
            span.select_given();
            self.show_span(span);
        }
    }

    /// Changes how the text selected across paragraphs looks: one undo step. It stays selected.
    fn format_span(&self, change: FormatChange) {
        let restyled = match self.span.borrow_mut().as_mut() {
            Some(span) => span.format(change),
            None => return,
        };
        if restyled.is_empty() {
            return;
        }
        let mut pages: Vec<usize> = restyled.iter().map(|r| r.page).collect();
        pages.sort_unstable();
        pages.dedup();
        let edit = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let mut edits: Vec<Edit> = restyled
                .into_iter()
                .map(|r| {
                    let edit = Edit::EditTextBlock {
                        page: r.page,
                        block: r.block,
                        text: r.text,
                        style: pdfcraft_engine::BlockStyle {
                            list_item: true,
                            ..block_style(&r.ranges, r.paragraph, None)
                        },
                    };
                    doc.with_room(&edit).unwrap_or(edit)
                })
                .collect();
            if edits.len() == 1 {
                edits.remove(0)
            } else {
                Edit::Batch {
                    label: "Format text".into(),
                    edits,
                }
            }
        };
        self.apply_pictures_edit(&pages, edit);
        // The paragraphs as the engine has them now (also when it refused); their letters have
        // moved and are asked for again.
        self.span_gen.set(self.span_gen.get() + 1);
        // Text that no longer fits may have moved to the next page: every page the selection
        // holds is asked for again, not only those restyled.
        let held: Vec<usize> = match self.span.borrow().as_ref() {
            Some(span) => span.pages(),
            None => pages,
        };
        if let Some(span) = self.span.borrow_mut().as_mut() {
            for page in held {
                span.add_page(page, self.span_parts(page));
            }
        }
        self.span_moved(false);
    }

    /// Removes the text selected across paragraphs and types `typed` in its place: one undo
    /// step, together with what is typed next. What is left of the paragraph the selection
    /// ends in joins the paragraph it starts in, and the cursor stands where the two meet.
    fn replace_span(&self, typed: &str) {
        self.replace_span_from(typed, None);
    }

    /// [`Self::replace_span`]; `caret` is where the caret stood before (a join of paragraphs by
    /// Backspace or Delete), which undo puts it back to.
    fn replace_span_from(&self, typed: &str, caret: Option<Place>) {
        let Some(span) = self.span.take() else { return };
        self.span_wanted.set(None);
        self.im.reset();
        self.remove_cursor_layer();
        let (first, last) = span.page_range();
        let start = span.boxes(first).first().map(|b| (first, b[0], b[1]));
        for page in first..=last {
            self.redraw_page_marks(page);
        }
        let Some(removal) = span.removal(typed) else {
            // Nothing is selected: the cursor is where the selection would start.
            self.edit_block_at(span.head(), Vec::new(), None);
            if !typed.is_empty() {
                self.change_draft(|d, _| {
                    d.insert(typed);
                    true
                });
            }
            return;
        };
        // The last paragraph first: one that is emptied is no paragraph any more, and those
        // after it on its page are then counted one lower.
        let mut emptied = removal.emptied;
        emptied.sort_unstable_by(|a, b| b.cmp(a));
        let mut pages: Vec<usize> = emptied.iter().map(|(page, _)| *page).collect();
        let (before, kept) = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let before: Vec<Edit> = emptied
                .iter()
                .map(|&(page, block)| {
                    let edit = Edit::EditTextBlock {
                        page,
                        block,
                        text: String::new(),
                        style: block_style(&[], ParagraphFormat::default(), None),
                    };
                    doc.with_room(&edit).unwrap_or(edit)
                })
                .collect();
            let kept = removal.kept.map(|kept| {
                let gone = emptied
                    .iter()
                    .filter(|(page, block)| *page == kept.page && *block < kept.block)
                    .count();
                let place = Place {
                    page: kept.page,
                    block: kept.block - gone,
                    at: kept.draft.cursor,
                };
                let edit = Edit::EditTextBlock {
                    page: place.page,
                    block: place.block,
                    text: kept.draft.text.clone(),
                    style: block_style(&kept.draft.ranges(), kept.draft.paragraph_format(), None),
                };
                (place, doc.with_room(&edit).unwrap_or(edit), kept)
            });
            (before, kept)
        };
        let mut edits = before.clone();
        if let Some((place, edit, _)) = &kept {
            edits.push(edit.clone());
            pages.push(place.page);
        }
        pages.sort_unstable();
        pages.dedup();
        let edit = if edits.len() == 1 {
            edits.remove(0)
        } else {
            Edit::Batch {
                label: "Delete text".into(),
                edits,
            }
        };
        // The font of the paragraph that stays, read before it changes.
        let family = kept.as_ref().and_then(|(_, _, k)| {
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
            let lines = d.text_lines(k.page);
            let blocks = d.text_blocks(k.page);
            Some(block_draft(blocks.get(k.block)?, &lines).2)
        });
        if !self.apply_pictures_edit(&pages, edit) {
            // Refused (a join that would run over a picture): nothing changed, and the caret
            // stays where the key was pressed.
            if let Some(place) = caret {
                self.edit_block_at(place, Vec::new(), None);
            }
            return;
        }
        // Text of more than one page replaced at once, in a document not made in Redsnout Editor, is
        // never replaced unseen: a Ctrl+A and letters meant for another field emptied a whole
        // book. Undo takes it back in one step.
        if pages.len() > 1 && !self.keeps_margins(pages[0]) {
            let n = pages.len();
            self.notify_undoable(&if typed.is_empty() {
                format!("Deleted the text of {n} pages")
            } else {
                format!("Replaced the text of {n} pages")
            });
        }
        if let (Some(before), Some((place, _, _))) = (caret, &kept)
            && let Some(doc) = self.doc.borrow_mut().as_mut()
        {
            let depth = doc.undo_maps.len();
            doc.caret_log.push(CaretStep {
                depth,
                page: before.page,
                block: before.block,
                before: Mark {
                    cursor: before.at,
                    anchor: None,
                },
                after: Mark {
                    cursor: place.at,
                    anchor: None,
                },
                after_in: Some((place.page, place.block)),
            });
        }
        if let Some(first) = pages.first() {
            self.pull_wanted(*first);
        }
        if kept.is_none() {
            // Nothing is left of the paragraphs: the cursor goes where they began.
            self.cursor_back(start);
            self.pull_back_later();
        }
        if let Some((place, _, kept)) = kept {
            let visit = Visit {
                original: kept.original,
                draft: kept.draft,
                family: family.unwrap_or_default(),
                top: kept.top,
            };
            // The paragraph that stays may have grown (a join): what it pushed past the end of
            // its page flows on to the next column or page.
            self.edit_block_at(place, before, Some(visit));
            if self.overflows(place.page) {
                self.flow_keeping_cursor(place.page, true);
            }
        }
    }

    /// Ends the typing without stopping it: the paragraph is about to be opened again (see
    /// `edit_block_at`). The page's picture on screen stays as it is, so what is drawn over it
    /// (spelling marks, the cursor) is kept too, until the engine's new picture comes.
    fn end_edit_keeping_picture(&self) {
        if let Some(old) = self.edit.take() {
            self.keep_picture(old);
        }
    }

    /// Puts a kept picture (see `keep_picture`) on the edit just made, if it is of page `index`.
    fn carry_picture(&self, kept: Option<KeptPicture>, index: usize) {
        if let Some((_, page, shown, caret)) = kept
            && page == index
            && let Some(e) = self.edit.borrow_mut().as_mut()
        {
            e.shown = Some(Shown {
                frozen: true,
                ..shown
            });
            e.last_caret.set(caret);
        }
    }

    /// Keeps the picture of the edit `old` for the paragraph that is opened next, if that
    /// happens at once (see `edit_block_at`).
    fn keep_picture(&self, old: Editing) {
        let caret = old.picture_caret();
        self.kept_picture
            .replace(old.shown.map(|s| (Instant::now(), old.page, s, caret)));
    }

    /// Starts typing into a paragraph, with the cursor at `place`. With `visit`, the paragraph
    /// was just rewritten as the visit's first edit, after the edits `before` (see
    /// `replace_span`): what is typed next is one undo step with those. Nothing happens when
    /// the page has no such paragraph.
    fn edit_block_at(&self, place: Place, before: Vec<Edit>, visit: Option<Visit>) {
        let index = place.page;
        self.note_page_foot(index);
        let kept_stash = self.kept_picture.take();
        let visit = visit.or_else(|| {
            let guard = self.doc.borrow();
            let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
            let lines = d.text_lines(index);
            let blocks = d.text_blocks(index);
            let b = blocks.get(place.block)?;
            let (text, formats, family) = block_draft(b, &lines);
            let a = d.measurement_to_view(index, [b.rect[0], b.rect[1]]).ok()?;
            let c = d.measurement_to_view(index, [b.rect[2], b.rect[3]]).ok()?;
            Some(Visit {
                original: text.clone(),
                draft: Draft::new(text, formats),
                family,
                top: a[1].min(c[1]),
            })
        });
        let Some(visit) = visit else {
            eprintln!("redsnout-editor: the paragraph to put the cursor in was not found");
            self.changed();
            return;
        };
        let Some(overlay) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index).map(|p| p.overlay.clone()))
        else {
            return;
        };
        let mut draft = visit.draft;
        draft.put_caret(place.at, None);
        // Whether the page has its last empty row hang (an item whose marker was taken away).
        draft.page_hang = self.page_hangs(index, place.block);
        draft.body_margin = self.margin_of(index, place.block, &draft);
        // How the page already sets the paragraph (centred, justified): what the buttons show.
        draft.shown_align = self.page_alignment(index, place.block);
        // Rewritten already: that is what the engine holds for this visit.
        let applied: Option<AppliedDraft> = (draft.text != visit.original || !before.is_empty())
            .then(|| (draft.text.clone(), draft.ranges(), draft.paragraph_format()));
        let applied_none = applied.is_none();
        let home_text = visit.original.clone();
        // The page's picture on screen already shows what the engine holds (the cursor only
        // moved here, nothing was changed): no new picture is coming.
        let drawn = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index))
            .is_some_and(|p| p.drawn && p.picture.paintable().is_some());
        let before_edit = self.edit.replace(Some(Editing {
            page: index,
            block: place.block,
            new_box: None,
            box_width: None,
            rows_made: 0,
            lead_made: 0,
            original: visit.original,
            writing: None,
            good: draft.clone(),
            draft,
            applied,
            before,
            placement: None,
            letters: Vec::new(),
            near_y: visit.top,
            text_wanted: true,
            click: None,
            family: visit.family,
            text_current: false,
            picture_current: drawn,
            waiting: None,
            shown: None,
            last_caret: Cell::new(None),
            step_left: Cell::new(None),
            picture_due: None,
            pull_tried: None,
            home: if applied_none {
                self.home_here(index, place.block, &home_text)
            } else {
                None
            },
            fresh: false,
            unsealed: None,
            step_from: None,
            lines_apart: false,
            held: self.page_indent(index, place.block),
            left_edge: None,
        }));
        // The page's picture on screen stays until the engine's new one arrives, and so do its
        // letters and the spelling marks and cursor drawn by them: not a frame without them.
        // When no new picture is coming, the old one is not kept: its cursor would stay where
        // it was, and the keys would seem to move nothing.
        let kept = kept_stash
            .filter(|_| !drawn)
            .filter(|(at, ..)| at.elapsed() < Duration::from_millis(300))
            .or_else(|| {
                let old = before_edit.filter(|_| !drawn)?;
                let caret = old.picture_caret();
                Some((Instant::now(), old.page, old.shown?, caret))
            });
        self.carry_picture(kept, index);
        self.fit_cursor_layer();
        overlay.add_overlay(&self.cursor_layer);
        self.cursor_layer.grab_focus();
        self.start_blink();
        // Wherever the caret went (Backspace into the page before, an undo), it is in sight.
        self.reveal_cursor();
        self.request_pages();
        self.changed();
    }

    /// The start of typing into paragraph `block` of page `page`, whose text is `text`, if the
    /// document is there to say how far its history has come.
    fn home_here(&self, page: usize, block: usize, text: &str) -> Option<Home> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        Some(Home {
            depth: doc.undo_maps.len(),
            epoch: doc.epoch,
            text: text.to_owned(),
            page,
            block,
        })
    }

    /// Ends typing into the paragraph; what was typed stays.
    pub fn stop_editing(&self) {
        self.flush_draft();
        let Some(mut e) = self.edit.take() else {
            self.pull_back_later();
            return;
        };
        let caret = e.picture_caret();
        self.kept_picture
            .replace(e.shown.take().map(|s| (Instant::now(), e.page, s, caret)));
        // The paragraph got shorter: its page may have room for what the next page starts with.
        if e.good.text.chars().count() < e.original.chars().count()
            || self.pull_due.get() == Some(e.page)
        {
            self.pull_wanted(e.page);
        }
        // It got longer: what it pushed past the end of the page moves on to the next page.
        if e.good.text.chars().count() > e.original.chars().count()
            || self.push_due.get() == Some(e.page)
        {
            self.push_wanted(e.page);
        }
        self.pull_back_later();
        self.stop_blink();
        // The input method asks where its widget is on screen: done while it is still there.
        self.im.focus_out();
        self.im.reset();
        self.remove_cursor_layer();
        self.changed();
    }

    /// Typing into a paragraph has paused. If the paragraph is shorter than it was, the room at
    /// the foot of its page is filled from the next page now; if it is longer, what it pushed
    /// past the end of the page moves on to the next page: as a word processor does while one
    /// types. What was typed so far and the move are one undo step; what is typed next is a new
    /// one.
    fn pull_on_pause(&self) {
        if self.span.borrow().is_some() {
            return;
        }
        self.flush_draft();
        let (page, grew) = {
            let mut edit = self.edit.borrow_mut();
            let Some(e) = edit.as_mut() else { return };
            let now = e.good.text.chars().count();
            let was = e.pull_tried.unwrap_or_else(|| e.original.chars().count());
            if e.applied.is_none() || now == was || e.draft.text != e.good.text {
                return;
            }
            e.pull_tried = Some(now);
            (e.page, now > was)
        };
        if grew {
            self.push_wanted(page);
            self.push_due.set(None);
        } else {
            self.pull_wanted(page);
            self.pull_due.set(None);
        }
        self.flow_keeping_cursor(page, grew);
        self.pull_back_later();
    }

    /// Moves content between `page` and the page after it (`push`: what overflows moves on;
    /// else room is filled) while a paragraph of one of the two is being typed into, and keeps
    /// the cursor at its letter: the visit starts anew from the paragraph as it is afterwards,
    /// found again by its text on its page or the pages beside it, whole or split between two
    /// pages (then the cursor goes to the part its letter is in).
    fn flow_keeping_cursor(&self, page: usize, push: bool) {
        let Some((home, text, near_y, cursor)) = self
            .edit
            .borrow()
            .as_ref()
            .map(|e| (e.page, e.good.text.clone(), e.near_y, e.good.cursor))
        else {
            return;
        };
        let epoch = |view: &Self| view.doc.borrow().as_ref().map(|d| d.epoch);
        let before = epoch(self);
        let split_mark = self
            .split_mark
            .get()
            .filter(|(_, place)| self.caret_place() == Some(*place));
        // Typing began here (see `Home`), if nothing else happened since.
        let typing_home = self
            .edit
            .borrow()
            .as_ref()
            .and_then(|e| e.home.clone())
            .filter(|h| Some(h.epoch) == before);
        if push {
            self.push_on(page);
        } else {
            self.pull_back(page);
        }
        if epoch(self) == before {
            return;
        }
        let spot = self.spot_of(home, near_y, &text, cursor);
        self.end_edit_keeping_picture();
        self.im.reset();
        self.remove_cursor_layer();
        match spot {
            Some(spot) => {
                self.edit_block_at(spot.place, Vec::new(), None);
                // Where the second half of a split paragraph is now (see `split_paragraph`).
                if let Some((depth, _)) = split_mark {
                    self.split_mark.set(self.caret_place().map(|c| (depth, c)));
                }
                let now = epoch(self);
                if let (Some(e), Some(h), Some(now)) =
                    (self.edit.borrow_mut().as_mut(), typing_home, now)
                {
                    e.home = Some(Home { epoch: now, ..h });
                }
                // Line ends typed at the end of the paragraph on its own page made their room
                // there already: typed again, they don't make it a second time.
                if spot.place.page == home
                    && let Some(e) = self.edit.borrow_mut().as_mut()
                {
                    e.rows_made = spot.again.matches('\n').count();
                }
                if !spot.again.is_empty() {
                    self.change_draft(|d, _| {
                        d.insert(&spot.again);
                        true
                    });
                    // The line ends typed again are longer than the paragraph on the page: a
                    // pause after taking them back is a shrinking that fills the page again.
                    if let Some(e) = self.edit.borrow_mut().as_mut() {
                        e.pull_tried = Some(e.draft.text.chars().count());
                    }
                }
            }
            None => {
                eprintln!(
                    "redsnout-editor: the paragraph typed into was not found after the pages moved"
                );
                self.stop_blink();
                self.cursor_back(Some((home, 0.0, near_y)));
                self.changed();
            }
        }
        self.request_pages();
    }

    /// Where byte `cursor` of `text` is now on page `home`, where it was typed about `near_y`
    /// points from the top, or on the page beside it.
    fn spot_of(&self, home: usize, near_y: f64, text: &str, cursor: usize) -> Option<refind::Spot> {
        let guard = self.doc.borrow();
        let d = guard.as_ref().and_then(|doc| doc.session.get(doc.id))?;
        let found = |page: usize| -> Vec<refind::Found> {
            let lines = d.text_lines(page);
            let Some(map) = ViewMap::of(d, page) else {
                return Vec::new();
            };
            d.text_blocks(page)
                .iter()
                .enumerate()
                .map(|(block, b)| {
                    let a = map.point([b.rect[0], b.rect[1]]);
                    let c = map.point([b.rect[2], b.rect[3]]);
                    refind::Found {
                        block,
                        text: block_draft(b, &lines).0,
                        top: a[1].min(c[1]),
                    }
                })
                .collect()
        };
        // One move takes it no farther than the page beside its own.
        let pages: Vec<(usize, Vec<refind::Found>)> = (home.saturating_sub(1)
            ..(home + 2).min(d.info.pages.len()))
            .map(|p| (p, found(p)))
            .collect();
        refind::find(&pages, home, near_y, text, cursor)
    }

    /// Before a paragraph format: the text being typed holds several paragraphs, and only the
    /// one with the cursor (or those selected) is meant. What was typed is finished, so that
    /// each is a paragraph of the page, and typing goes on in the one meant.
    fn settle_paragraphs(&self) {
        let others = |e: &Editing| e.paragraphs(&e.draft.text) && e.draft.has_other_lines();
        if !self.edit.borrow().as_ref().is_some_and(others) {
            return;
        }
        self.flush_draft();
        // The flush may have refused the draft: then there is nothing to go on from.
        let Some((page, text, near_y, draft, end, size, family, new_box)) =
            self.edit.borrow().as_ref().and_then(|e| {
                let size = e.draft.caret_format().size;
                (e.draft.text == e.good.text).then(|| {
                    (
                        e.page,
                        e.good.text.clone(),
                        e.near_y,
                        e.draft.clone(),
                        e.draft.on_trailing_empty_line(),
                        size,
                        e.family.clone(),
                        e.new_box,
                    )
                })
            })
        else {
            return;
        };
        let spot = |at: usize| self.spot_of(page, near_y, &text, at);
        let Some(head) = spot(draft.cursor) else {
            return;
        };
        let anchor = draft.anchor.and_then(spot);
        if let Some(breaks) = end {
            // The next paragraph has no letter yet, so the page has nothing of it: it gets a
            // text box of its own, as many lines below.
            let Some([x0, below, x1]) = self.box_below(head.place, new_box) else {
                return;
            };
            let top = below + (1.2 * breaks as f64 - 1.07) * size;
            let family = new_box.map_or_else(|| standard_family(&family), |nb| nb.family);
            let rect = [x0, top, x1, top + size * 2.0];
            self.start_new_text_box(head.place.page, rect, family, size, BoxKind::Below);
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                let mut next = Draft::empty(draft.caret_format());
                next.set_paragraph_format(draft.paragraph_format());
                e.good = next.clone();
                e.draft = next;
            }
            return;
        }
        self.end_edit_keeping_picture();
        self.im.reset();
        self.remove_cursor_layer();
        match anchor {
            Some(anchor)
                if (anchor.place.page, anchor.place.block)
                    != (head.place.page, head.place.block) =>
            {
                let parts = self.span_parts(anchor.place.page);
                if let Some(mut span) = Span::new(parts, anchor.place) {
                    self.load_span_pages(&mut span, head.place.page);
                    span.head_to(head.place);
                    self.show_span(span);
                }
            }
            anchor => {
                self.edit_block_at(head.place, Vec::new(), None);
                if let Some(e) = self.edit.borrow_mut().as_mut() {
                    let cursor = e.draft.cursor;
                    e.draft.put_caret(cursor, anchor.map(|a| a.place.at));
                }
            }
        }
    }

    /// Where a new text box goes under paragraph `place`, in points: its left edge, the foot of
    /// the paragraph, its right edge. Between the page's margins, or as wide as the box or the
    /// paragraph above.
    fn box_below(&self, place: Place, new_box: Option<NewBox>) -> Option<[f64; 3]> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let d = doc.session.get(doc.id)?;
        let blocks = d.text_blocks(place.page);
        let b = blocks.get(place.block)?;
        let a = d
            .measurement_to_view(place.page, [b.rect[0], b.rect[1]])
            .ok()?;
        let c = d
            .measurement_to_view(place.page, [b.rect[2], b.rect[3]])
            .ok()?;
        let foot = a[1].max(c[1]);
        let width = doc.pages.get(place.page)?.width_pt;
        Some(match (new_box, d.page_margins(place.page)) {
            (_, Some([_, right, _, left])) => [left, foot, width - right],
            (Some(nb), None) => [nb.rect_view[0], foot, nb.rect_view[2]],
            (None, None) => [a[0].min(c[0]), foot, a[0].max(c[0])],
        })
    }

    /// Page `page` just lost text or a picture (the last change made): the room at its foot is
    /// to be filled from the pages after it.
    fn pull_wanted(&self, page: usize) {
        self.pull_due.set(Some(page));
        self.pull_after
            .set(self.doc.borrow().as_ref().map(|d| d.epoch));
    }

    /// Remembers how low page `page` goes, the first time the caret comes to it: before anything
    /// is typed on it.
    fn note_page_foot(&self, page: usize) {
        if self.page_foot.borrow().contains_key(&page) {
            return;
        }
        let guard = self.doc.borrow();
        let lowest = guard
            .as_ref()
            .and_then(|doc| doc.session.get(doc.id))
            .and_then(|d| d.page_lowest(page));
        if let Some(low) = lowest {
            self.page_foot.borrow_mut().insert(page, low);
        }
    }

    /// Page `page` just gained text (the last change made): what overflows it is to move on to
    /// the pages after it.
    fn push_wanted(&self, page: usize) {
        self.push_due.set(Some(page));
        self.pull_after
            .set(self.doc.borrow().as_ref().map(|d| d.epoch));
    }

    /// Whether the text of `page` stays on it (`OpenDoc::laid_out_with_pictures`).
    fn laid_out_with_pictures(&self, page: usize) -> bool {
        let guard = self.doc.borrow();
        guard
            .as_ref()
            .is_some_and(|doc| doc.laid_out_with_pictures(page))
    }

    /// Moves what overflows `page` (text was typed and what lay under it went past where the
    /// pages end) to the top of the page after it, whose content moves down. That page is then
    /// due in turn (`push_due`), so the pages after follow one by one until one has room. The
    /// document's last page gets a new page after it in the same step. Undo takes the moves and
    /// the new page back together with the typing that began them.
    fn push_on(&self, page: usize) {
        if self.laid_out_with_pictures(page) {
            return;
        }
        let started = Instant::now();
        let count = self.page_count();
        let last = page + 1 >= count;
        // How low this page went before the typing: what was that low already stays.
        let lowest = self.page_foot.borrow().get(&page).copied();
        if last {
            let over = self.doc.borrow().as_ref().is_some_and(|doc| {
                doc.session.get(doc.id).is_some_and(|d| match lowest {
                    Some(lowest) => d.page_overflows_from(page, lowest),
                    None => d.page_overflows(page),
                })
            });
            if !over {
                return;
            }
        }
        let map = last.then(|| PageMap::insert(count, count, 1));
        let pushed = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let joined = self.pull_after.get() == Some(doc.epoch);
            // What opens the next page before the text is pushed on to it.
            let opening = doc
                .session
                .get(doc.id)
                .and_then(|d| d.first_band_start(page + 1))
                .filter(|_| !last);
            // How low the next page went before this push.
            let next_lowest = doc
                .session
                .get(doc.id)
                .and_then(|d| d.page_lowest(page + 1))
                .filter(|_| !last);
            let edit = match (last, lowest) {
                (true, Some(lowest)) => Edit::PushToNextPageAutoFrom { page, lowest },
                (true, None) => Edit::PushToNextPageAuto { page },
                (false, Some(lowest)) => Edit::PushToNextPageFrom { page, lowest },
                (false, None) => Edit::PushToNextPage { page },
            };
            let result = doc.apply(edit, map.clone());
            if let (Ok(_), Some(low)) = (&result, next_lowest) {
                self.page_foot.borrow_mut().entry(page + 1).or_insert(low);
            }
            if let Err(e) = &result
                && last
            {
                eprintln!("redsnout-editor: page {} overflows, but: {e}", page + 1);
            }
            let pushed = result.is_ok();
            if pushed {
                if doc
                    .session
                    .get(doc.id)
                    .is_some_and(|d| d.page_margins(page).is_none())
                {
                    self.pushed_text.borrow_mut().entry(page).or_insert(opening);
                }
                if joined {
                    doc.join_last();
                    self.pull_after.set(Some(doc.epoch));
                }
                for p in [page, page + 1] {
                    if let Some(p) = doc.pages.get_mut(p) {
                        p.drawn = false;
                        p.boxes = None;
                    }
                }
            }
            pushed
        };
        eprintln!(
            "redsnout-editor: moving what overflows page {} on to the next: {} in {} ms",
            page + 1,
            if pushed { "moved" } else { "nothing overflows" },
            started.elapsed().as_millis()
        );
        if !pushed {
            return;
        }
        if let Some(map) = &map {
            // The pages are built anew: the cursor comes off the old one first. Who was typing
            // puts it back (see `flow_keeping_cursor`).
            self.remove_cursor_layer();
            // So does the frame of a selected picture, which stays where it is.
            let picture = self.picture.borrow_mut().take();
            let typed_at = self.typed_at.take();
            self.restructure(map);
            if let Some(mut picture) = picture {
                picture.drag = None;
                self.select_picture(picture);
                self.typed_at.replace(typed_at);
            }
        }
        for p in [page, page + 1] {
            self.room_again(p);
        }
        self.push_due.set(Some(page + 1));
        self.page_edited(page);
        self.page_edited(page + 1);
        self.request_pages();
        self.changed();
    }

    /// The latest change pushed text under the foot of its page, a page whose text does not
    /// move on to the next one (`laid_out_with_pictures`): it is cut off there and shows
    /// nowhere, in the saved file either. Said once a page; a page whose text moves on says
    /// nothing, as the text goes on to the next page. (An edit of the page's text that would
    /// do so is refused, see `OpenDoc::keep_text`.)
    fn tell_cut_off(&self) {
        let cut = match self.doc.try_borrow() {
            Ok(guard) => guard.as_ref().and_then(|d| d.last_cut),
            Err(_) => return,
        };
        let Some(cut) = cut else { return };
        if !self.laid_out_with_pictures(cut.page) {
            return;
        }
        let told = match self.doc.try_borrow() {
            Ok(guard) => guard
                .as_ref()
                .is_some_and(|d| d.cut_told.borrow_mut().insert(cut.page)),
            Err(_) => false,
        };
        if told {
            eprintln!("redsnout-editor: {cut}");
            self.notify(
                if self.can_undo() {
                    "Some text at the bottom of this page no longer fits and was cut off. Undo brings it back."
                } else {
                    "Some text at the bottom of this page no longer fits and was cut off."
                },
            );
        }
    }

    /// Text of `page` moved: it makes room again for the pictures there it makes room for, as one
    /// step with what moved it.
    fn room_again(&self, page: usize) {
        let mut guard = self.doc.borrow_mut();
        let Some(doc) = guard.as_mut() else { return };
        let Some(w) = doc.reflow.get(&page) else {
            return;
        };
        let edit = Edit::WrapText {
            page,
            base: None,
            around: w.around.iter().copied().collect(),
            beside: w.beside.iter().copied().collect(),
            leave: false,
        };
        let joined = self.pull_after.get() == Some(doc.epoch);
        match doc.apply(edit, None) {
            Ok(()) => {
                doc.join_last();
                doc.rebase(page);
                if joined {
                    self.pull_after.set(Some(doc.epoch));
                }
            }
            Err(e) => eprintln!(
                "redsnout-editor: the text of page {} makes no room again: {e}",
                page + 1
            ),
        }
    }

    /// Fills the room a deletion left at the foot of a page from the page after it, as soon as
    /// the program is idle and nothing is being typed into either page (a click that ended one
    /// paragraph's editing may have started another's: its place must not move under it), nor
    /// anywhere else once the engine holds a draft of it (the next draft replaces the last
    /// change, which must be that draft).
    fn pull_back_later(&self) {
        if self.pull_due.get().is_none() && self.push_due.get().is_none() {
            return;
        }
        let me = self.me.clone();
        glib::idle_add_local_once(move || {
            let Some(view) = me.upgrade() else { return };
            // What overflows moves on first; then room is filled.
            let (page, push) = match (view.push_due.get(), view.pull_due.get()) {
                (Some(page), _) => (page, true),
                (None, Some(page)) => (page, false),
                (None, None) => return,
            };
            // Typing whose draft the engine holds must stay the last change: it waits (a pause
            // in the typing sees to its own page). A cursor that only stands in one of the two
            // pages is kept at its letter.
            // So is one anywhere when the last page gets a page after it: all are built anew.
            let last = push && page + 1 == view.page_count();
            let (holds, beside) = view.edit.borrow().as_ref().map_or((false, false), |e| {
                (
                    e.applied.is_some(),
                    last || e.page == page || e.page == page + 1,
                )
            });
            if view.span.borrow().is_some() || view.job.borrow().is_some() || holds {
                return;
            }
            if push {
                view.push_due.set(None);
            } else {
                view.pull_due.set(None);
            }
            if beside {
                view.flow_keeping_cursor(page, push);
            } else if push {
                view.push_on(page);
            } else {
                view.pull_back(page);
            }
            // The page after it gave or took: it follows in turn.
            view.pull_back_later();
        });
    }

    /// Moves the first paragraphs, pictures and shapes of the page after `page` into the room at
    /// the foot of `page`, as many whole ones as fit, and the rest of that page up. Nothing
    /// happens when nothing fits. The page that gave is then due in turn (`pull_due`), so the
    /// pages after follow one by one, up to a page that ended short before it gave (a chapter's
    /// last page: the next chapter stays on a page of its own). Undo takes all of it back
    /// together with the deletion that began it.
    fn pull_back(&self, page: usize) {
        let started = Instant::now();
        let (pulled, goes_on) = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            if page + 1 >= doc.pages.len() {
                return;
            }
            // A page of a document that keeps no margins may end early on purpose: only what
            // typing pushed away from it is pulled back.
            let keeps = doc
                .session
                .get(doc.id)
                .is_some_and(|d| d.page_margins(page).is_some());
            let pushed = self.pushed_text.borrow().get(&page).cloned();
            if !keeps && pushed.is_none() {
                return;
            }
            let until = pushed.flatten();
            let short = doc
                .session
                .get(doc.id)
                .is_none_or(|d| d.page_ends_short(page + 1));
            let joined = self.pull_after.get() == Some(doc.epoch);
            let edit = match &until {
                Some(until) => Edit::PullFromNextPageUntil {
                    page,
                    until: until.clone(),
                },
                None => Edit::PullFromNextPage { page },
            };
            let pulled = doc.apply(edit, None).is_ok();
            // What typing pushed away is asked for again until nothing more of it comes back (it
            // stops at the paragraph that was first there); without that paragraph to stop at,
            // once.
            if !pulled || until.is_none() {
                self.pushed_text.borrow_mut().remove(&page);
            }
            if pulled {
                if joined {
                    doc.join_last();
                    self.pull_after.set(Some(doc.epoch));
                }
                for p in [page, page + 1] {
                    if let Some(p) = doc.pages.get_mut(p) {
                        p.drawn = false;
                        p.boxes = None;
                    }
                }
            }
            (pulled, pulled && !short)
        };
        eprintln!(
            "redsnout-editor: pulling content back to page {} from the next: {} in {} ms",
            page + 1,
            if pulled { "moved" } else { "nothing fits" },
            started.elapsed().as_millis()
        );
        if !pulled {
            return;
        }
        for p in [page, page + 1] {
            self.room_again(p);
        }
        if goes_on {
            self.pull_due.set(Some(page + 1));
        }
        self.page_edited(page);
        self.page_edited(page + 1);
        self.request_pages();
        self.changed();
    }

    /// Takes the cursor layer off its page. Had it the keyboard focus, no widget has it then:
    /// GTK would otherwise give it to the next widget in the window, a zoom button, which the
    /// next Space or Return would press.
    fn remove_cursor_layer(&self) {
        if self.cursor_layer.has_focus()
            && let Some(root) = self.cursor_layer.root()
        {
            root.set_focus(None::<&gtk::Widget>);
        }
        if let Some(parent) = self.cursor_layer.parent().and_downcast::<gtk::Overlay>() {
            parent.remove_overlay(&self.cursor_layer);
        }
    }

    /// Starts the cursor's blink anew: it stays lit a while first, as after every key.
    fn start_blink(&self) {
        if let Some(old) = self.blink.take() {
            old.remove();
        }
        self.blink_start.set(Instant::now());
        self.blink_rests.set(false);
        self.cursor_light.set(1.0);
        self.blink_on();
    }

    /// Ends the cursor's blink: the cursor goes.
    fn stop_blink(&self) {
        if let Some(blink) = self.blink.take() {
            blink.remove();
        }
        self.blink_rests.set(false);
    }

    /// Waits for the blink's next change, shows it, and so on until the cursor goes. Like the
    /// text fields of GTK, the cursor stops blinking and stays lit when nothing was typed or
    /// clicked for the system's blink timeout (10 seconds unless set otherwise): it blinked on
    /// for good, each fade drawn frame by frame, and the idle window took a tenth of a core.
    fn blink_on(&self) {
        let settings = gtk::Settings::default();
        // Without animations (a setting of the system's) the cursor goes on and off at once.
        let fades = settings
            .as_ref()
            .is_none_or(|s| s.is_gtk_enable_animations());
        let timeout = Duration::from_secs(
            settings
                .as_ref()
                .map_or(10, |s| s.gtk_cursor_blink_timeout())
                .max(1) as u64,
        );
        let (_, wait) = blink_light(self.blink_start.get().elapsed(), fades);
        let me = self.me.clone();
        let source = glib::timeout_add_local_once(wait, move || {
            let Some(view) = me.upgrade() else { return };
            view.blink.replace(None);
            let since = view.blink_start.get().elapsed();
            let rests = since >= timeout;
            let light = if rests {
                1.0
            } else {
                blink_light(since, fades).0
            };
            if view.cursor_light.replace(light) != light {
                view.cursor_layer.queue_draw();
            }
            if rests {
                view.blink_rests.set(true);
            } else {
                view.blink_on();
            }
        });
        self.blink.replace(Some(source));
    }

    /// Draws on page `index` the highlight of the text selected across paragraphs, if any.
    fn draw_span(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let boxes = match self.span.borrow().as_ref() {
            Some(span) => span.boxes(index),
            None => return,
        };
        if boxes.is_empty() {
            return;
        }
        let per_point = f64::from(area.width()) / width_pt;
        let accent = crate::ACCENT;
        cr.set_source_rgba(
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
            0.3,
        );
        for [x0, y0, x1, y1] in boxes {
            cr.rectangle(
                x0 * per_point,
                y0 * per_point,
                (x1 - x0) * per_point,
                (y1 - y0) * per_point,
            );
        }
        let _ = cr.fill();
    }

    /// Draws the selection's highlight, or else the blinking cursor.
    fn draw_cursor(&self, area: &gtk::DrawingArea, cr: &gtk::cairo::Context) {
        let _t = trace::timed("draw cursor layer");
        let edit = self.edit.borrow();
        let Some(e) = edit.as_ref() else {
            // The layer is the frame's box (see `fit_cursor_layer`): drawn in page pixels.
            cr.translate(
                -f64::from(area.margin_start()),
                -f64::from(area.margin_top()),
            );
            if self.object_mode() {
                self.draw_objects(f64::from(area.width()), cr);
            }
            self.draw_picture_frame(area, cr);
            return;
        };
        let Some(width_pt) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(e.page).map(|p| p.width_pt))
        else {
            return;
        };
        let per_point = f64::from(area.width()) / width_pt;
        // The layer covers a band of the page (see `fit_cursor_layer`): drawn in page pixels.
        let offset = f64::from(area.margin_top());
        cr.translate(0.0, -offset);
        // A newer draft than the picture shows: its change is drawn over the picture until the
        // engine's own picture of it comes.
        let preview = e
            .shown
            .as_ref()
            .filter(|s| !s.frozen && !s.draft.same_content(&e.draft))
            .and_then(|s| {
                let measure = |ch: char, f: &Format| system_font_advance(cr, &e.family, ch, f);
                s.placement
                    .preview(&s.draft, &e.draft, &measure)
                    .map(|p| (s, p))
            });
        if let Some((shown, p)) = &preview {
            draw_preview(cr, shown, p, &e.family, per_point, width_pt);
        }
        // Subtle dashed border while a text box placed by hand awaits its first characters.
        if e.placement.is_none()
            && e.applied.is_none()
            && let Some(nb) = e.new_box.filter(|nb| nb.kind == BoxKind::Placed)
        {
            let [x0, y0, x1, y1] = nb.rect_view;
            let accent = crate::ACCENT;
            cr.set_source_rgba(
                f64::from(accent.red()),
                f64::from(accent.green()),
                f64::from(accent.blue()),
                0.45,
            );
            cr.set_line_width(1.0);
            cr.set_dash(&[4.0, 3.0], 0.0);
            cr.rectangle(
                x0 * per_point,
                y0 * per_point,
                (x1 - x0) * per_point,
                (y1 - y0) * per_point,
            );
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
        // Inline spell-check red wavy underlines under misspelled words. They are placed by the
        // picture on screen and move with its preview, so they stay while the engine is busy.
        let mut marks = 0;
        if self.spellcheck_enabled.get()
            && let Some(shown) = e.shown.as_ref()
        {
            let checker = SpellChecker::global();
            if checker.is_loaded() && self.page_reads_english(e.page) {
                let moved = preview.as_ref().map(|(_, p)| p);
                for span in checker.misspelled_spans(&e.draft.text) {
                    // A word is judged once it is finished, not letter by letter.
                    if e.writing == Some(e.draft.cursor)
                        && being_written(&e.draft.text, &span.range, e.draft.cursor)
                    {
                        continue;
                    }
                    let Some(range) =
                        unchanged_range(&shown.draft.text, &e.draft.text, &span.range)
                    else {
                        continue;
                    };
                    for word in shown.placement.boxes(&shown.draft, range) {
                        marks += 1;
                        let [x0, _, x1, y1] = moved.map_or(word, |p| p.moved(word));
                        draw_wavy_underline(
                            cr,
                            x0 * per_point,
                            x1 * per_point,
                            y1 * per_point + 1.0,
                        );
                    }
                }
            }
        }
        if trace::on() {
            trace::note(&format!(
                "draw frame: marks={marks} preview_shift={:?} shown={} current={}",
                preview.as_ref().map(|(_, p)| p.shift),
                e.shown.is_some(),
                e.shown
                    .as_ref()
                    .is_some_and(|s| s.draft.same_content(&e.draft)),
            ));
        }
        if let (Some(range), Some(p)) = (e.draft.selection(), e.placement.as_ref()) {
            // GNOME's blue accent (the system's accent is not followed, see main.rs),
            // see-through so the text stays readable, as GNOME highlights selected text.
            let accent = crate::ACCENT;
            cr.set_source_rgba(
                f64::from(accent.red()),
                f64::from(accent.green()),
                f64::from(accent.blue()),
                0.3,
            );
            for [x0, y0, x1, y1] in p.boxes(&e.draft, range) {
                cr.rectangle(
                    x0 * per_point,
                    y0 * per_point,
                    (x1 - x0) * per_point,
                    (y1 - y0) * per_point,
                );
            }
            let _ = cr.fill();
            return;
        }
        // A thin line: upright, or lying for text turned on its side.
        let cursor = match &preview {
            Some((_, p)) => p.cursor.map(|(x, top, bottom)| [x, top, x, bottom]),
            // A line break was typed or taken away, or the edit was replaced, and the engine
            // has not drawn it yet: the picture is as it was, and so is the cursor, until the
            // new picture comes.
            None if e
                .shown
                .as_ref()
                .is_some_and(|s| s.frozen || s.draft.breaks_differ(&e.draft)) =>
            {
                e.last_caret.get()
            }
            None => e
                .placement
                .as_ref()
                .and_then(|p| p.caret(&e.draft))
                .or_else(|| {
                    // Also while the first letters typed are on their way to the page.
                    let waits = e.applied.is_none() || !e.text_current;
                    e.new_box
                        .filter(|_| waits)
                        .map(|nb| nb.caret(e.before_cursor()))
                }),
        };
        if trace::on() {
            trace::note(&format!("draw caret: {cursor:?}"));
        }
        let Some([x0, y0, x1, y1]) = cursor else {
            return;
        };
        e.last_caret.set(Some([x0, y0, x1, y1]));
        if self.cursor_light.get() <= 0.0 || !area.has_focus() {
            return;
        }
        cr.set_source_rgba(0.0, 0.0, 0.0, self.cursor_light.get());
        // Two pixels wide, on whole pixels so that it is as sharp at every letter. It starts
        // where the letter before it ends, so that it does not cover that letter.
        let upright = x0 == x1;
        let (left, top) = (
            (x0 * per_point).round() - if upright { 0.0 } else { 1.0 },
            (y0 * per_point).round() - 1.0,
        );
        cr.rectangle(
            left,
            top,
            ((x1 - x0) * per_point).round() + 2.0,
            ((y1 - y0) * per_point).round() + 2.0,
        );
        let _ = cr.fill();
        let rect = gdk::Rectangle::new(
            (x0 * per_point) as i32,
            (y0 * per_point - offset) as i32,
            ((x1 - x0) * per_point) as i32 + 1,
            ((y1 - y0) * per_point) as i32 + 1,
        );
        self.im.set_cursor_location(&rect);
    }

    /// A new text layer of the edited page: find the paragraph's letters in it. It shows the
    /// draft the engine holds (`good`), which typing may have left behind already.
    fn take_text(&self, page: usize, text: &pdfcraft_render::PageText) {
        let _t = trace::timed("take_text (the page's letters arrived)");
        let mut edit = self.edit.borrow_mut();
        let Some(e) = edit.as_mut().filter(|e| e.page == page) else {
            return;
        };
        e.text_wanted = false;
        e.text_current = true;
        let clicked_already = e.click.is_none();
        let letters = page_letters(text);
        // Between the paragraph's own edges first: see `Placement::find_across`.
        let across = e
            .new_box
            .is_none()
            .then(|| self.block_view_rect(e.page, e.block))
            .flatten()
            .map(|r| (r[0], r[2]));
        e.placement = Placement::find_across(&letters, &e.good, across, e.near_y);
        e.letters = letters;
        // A click waits until the letters are those of the draft it is turned into a place in.
        let current = e.draft.same_content(&e.good);
        match &e.placement {
            Some(p) => {
                e.near_y = p.top();
                if current
                    && let Some((x, y, presses)) = e.click.take()
                    && let Some(at) = p.offset_near(&e.draft, x, y)
                {
                    if presses >= 3 {
                        e.draft.select_all();
                    } else if presses == 2 {
                        e.draft.select_word(at);
                    } else {
                        e.draft.cursor = at;
                    }
                }
            }
            None => {
                eprintln!("redsnout-editor: the edited paragraph was not found in the page's text")
            }
        }
        let selected_now = e.click.is_none() && e.draft.selection().is_some();
        // A caret that went up or down into this paragraph before its letters were known goes
        // to the column it aimed for.
        if let Some((x, at)) = self.goal_wait.get()
            && at == (e.page, e.block, e.draft.cursor)
            && e.draft.same_content(&e.good)
            && e.draft.selection().is_none()
        {
            self.goal_wait.set(None);
            if let Some(p) = &e.placement
                && let Some(c) = p.caret(&e.draft)
                && let Some(to) = p.offset_near(&e.draft, x, (c[1] + c[3]) / 2.0)
            {
                e.draft.cursor = to;
                self.goal_x.set(Some((x, (e.page, e.block, to))));
            }
        }
        let waiting = e.waiting.take();
        let on_screen = e.picture_current;
        drop(edit);
        // A double click on a paragraph just opened selects its word only now.
        if selected_now && !clicked_already {
            self.paint_if_selected();
        }
        let picture = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(page).map(|p| p.picture.clone()));
        if let Some(picture) = picture {
            match waiting {
                Some(result) => self.show_edited(&picture, result),
                // The picture on screen already shows the draft the engine holds.
                None if on_screen => {
                    if let Some(texture) = picture.paintable().and_downcast::<gdk::Texture>() {
                        self.set_shown(texture);
                    }
                }
                None => {}
            }
        }
        self.fit_cursor_layer();
        self.cursor_layer.queue_draw();
        self.reveal_cursor();
        self.changed();
        if let Some((index, px, py)) = self.span_wanted.take() {
            self.drag_span(index, px, py);
        }
        self.release_held_steps(false);
    }

    /// Puts a picture of the edited page on screen. It shows the draft the engine holds; once
    /// that draft's letters are known too (see `take_text`), the preview of newer drafts is
    /// drawn from it, in the same frame as the picture appears.
    fn show_edited(&self, picture: &gtk::Picture, result: RenderedPage) {
        let _t = trace::timed("show_edited (the edited page's picture arrived)");
        trace::note(&format!(
            "picture of the edited page arrived: {} x {} pixels",
            result.width, result.height
        ));
        let known = self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.page == result.request.page && e.text_current);
        if !known {
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                e.waiting = Some(result);
            }
            return;
        }
        if result.error.is_some() {
            show_result(picture, result);
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                e.shown = None;
                e.picture_due = None;
            }
            return;
        }
        let texture = texture_of(result);
        picture.set_paintable(Some(&texture));
        self.set_shown(texture);
    }

    /// The edited page's picture on screen is `texture`, of the draft the engine holds.
    fn set_shown(&self, texture: gdk::Texture) {
        if let Some(e) = self.edit.borrow_mut().as_mut() {
            e.picture_current = true;
            e.picture_due = None;
            e.shown = e.placement.clone().map(|placement| Shown {
                draft: e.good.clone(),
                placement,
                texture,
                frozen: false,
                surface: std::cell::OnceCell::new(),
            });
        }
        self.fit_cursor_layer();
        self.cursor_layer.queue_draw();
    }

    /// Searches the whole document for `query`, ignoring case (a line break inside a paragraph
    /// counts as a space). Typing into a paragraph ends first. The pages' texts are gathered
    /// in the background, from the current page on; matches arrive page by page and each
    /// arrival calls the search-change callback. The first match from the current page on
    /// becomes the current one and is gone to. An empty query clears the search; the query
    /// already searched for does nothing.
    /// Searches the whole document for `query` with case-sensitivity and whole-word options.
    pub fn search_opts(&self, query: &str, case_sensitive: bool, whole_words: bool) {
        self.stop_editing();
        let query = query.trim();
        let count = self.page_count();
        if query.is_empty() || count == 0 {
            return self.clear_search();
        }
        if self.search.borrow().as_ref().is_some_and(|r| {
            r.query == query && r.case_sensitive == case_sensitive && r.whole_words == whole_words
        }) {
            return;
        }
        let start = self.current_page();
        self.search.replace(Some(Results::new_opts(
            query,
            case_sensitive,
            whole_words,
            count,
            start,
        )));
        self.search_started.set(Some(Instant::now()));
        self.redraw_marks();
        self.request_pages();
        self.tell_search();
    }

    /// Replaces the currently highlighted search match with `with` (one undo step), reporting
    /// skipped reasons via toast.
    pub fn replace_current(&self, find: &str, with: &str, case_sensitive: bool, whole_words: bool) {
        self.stop_editing();
        let find = find.trim();
        if find.is_empty() {
            return;
        }
        let anchor = self
            .search
            .borrow()
            .as_ref()
            .and_then(Results::current_anchor);
        let Some((page, start, end)) = anchor else {
            self.notify("No active match to replace");
            return;
        };
        let query = pdfcraft_engine::find_replace::Replace {
            find: find.to_owned(),
            with: with.to_owned(),
            case_sensitive,
            whole_words,
        };
        let which = pdfcraft_engine::find_replace::Which::At { page, start, end };
        let planned = {
            let guard = self.doc.borrow();
            let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
                return;
            };
            d.plan_replace(&[page], &query, which, None)
        };
        match planned {
            Ok(plan) => {
                if let Some(edit) = plan.edit
                    && self.apply_pictures_edit(&plan.pages, edit)
                {
                    if let Some(results) = self.search.borrow_mut().as_mut() {
                        for &p in &plan.pages {
                            results.forget(p);
                        }
                    }
                    self.redraw_marks();
                    self.request_pages();
                    self.tell_search();
                } else if let Some((why, _)) = plan.skipped.iter().next() {
                    self.notify(&format!(
                        "This match can't be replaced: {}.",
                        skip_in_plain_words(*why)
                    ));
                } else {
                    self.notify("Nothing replaced");
                }
            }
            Err(e) => self.report(&e.to_string()),
        }
    }

    /// Replaces every editable match in the document with `with` (one undo step), reporting how
    /// many occurrences were replaced via toast.
    pub fn replace_all(&self, find: &str, with: &str, case_sensitive: bool, whole_words: bool) {
        self.stop_editing();
        let find = find.trim();
        if find.is_empty() {
            return;
        }
        let pages: Vec<usize> = (0..self.page_count()).collect();
        if pages.is_empty() {
            return;
        }
        let query = pdfcraft_engine::find_replace::Replace {
            find: find.to_owned(),
            with: with.to_owned(),
            case_sensitive,
            whole_words,
        };
        let planned = {
            let guard = self.doc.borrow();
            let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
                return;
            };
            d.plan_replace(
                &pages,
                &query,
                pdfcraft_engine::find_replace::Which::All,
                None,
            )
        };
        match planned {
            Ok(plan) => {
                let msg = replace_all_summary(plan.replaced, &plan.skipped);
                if let Some(edit) = plan.edit
                    && self.apply_pictures_edit(&plan.pages, edit)
                {
                    if let Some(results) = self.search.borrow_mut().as_mut() {
                        for &p in &plan.pages {
                            results.forget(p);
                        }
                    }
                    self.redraw_marks();
                    self.request_pages();
                    self.tell_search();
                }
                self.notify(&msg);
            }
            Err(e) => self.report(&e.to_string()),
        }
    }

    /// Ends the search: no matches, no marks.
    pub fn clear_search(&self) {
        if self.search.take().is_some() {
            self.redraw_marks();
        }
        self.search_started.set(None);
        self.request_pages();
        self.tell_search();
    }

    /// How many matches have been found so far (0 with no search).
    pub fn search_count(&self) -> usize {
        self.search.borrow().as_ref().map_or(0, Results::count)
    }

    /// The current match's number among the matches found so far, from 0.
    pub fn search_current(&self) -> Option<usize> {
        self.search
            .borrow()
            .as_ref()
            .and_then(Results::current_index)
    }

    /// Whether the search still has pages to look through.
    pub fn is_searching(&self) -> bool {
        self.search.borrow().as_ref().is_some_and(Results::pending)
    }

    /// Goes to the next match, after the last one back to the first.
    pub fn search_next(&self) {
        self.step_search(true);
    }

    /// Goes to the previous match, before the first one round to the last.
    pub fn search_prev(&self) {
        self.step_search(false);
    }

    /// Calls `f` whenever the match count, the current match, or whether the search is still
    /// running changes.
    pub fn connect_search_change(&self, f: impl Fn() + 'static) {
        self.on_search_change.replace(Some(Box::new(f)));
    }

    fn step_search(&self, forward: bool) {
        self.stop_editing();
        let (old, new) = {
            let mut guard = self.search.borrow_mut();
            let Some(results) = guard.as_mut() else {
                return;
            };
            let old = results.current();
            (old, results.step(forward))
        };
        if let Some((page, _)) = old {
            self.redraw_page_marks(page);
        }
        if let Some((page, i)) = new {
            self.show_match(page, i);
        }
        self.tell_search();
    }

    /// Tells the search-change callback, if what it shows has changed since it was last told.
    fn tell_search(&self) {
        let now = self.search.borrow().as_ref().map_or((0, None, false), |r| {
            (r.count(), r.current_index(), r.pending())
        });
        if self.search_told.replace(Some(now)) == Some(now) {
            return;
        }
        if let Some(f) = self.on_search_change.borrow().as_ref() {
            f();
        }
    }

    /// A text layer of page `page` arrived (`None`: the engine could not read its text): the
    /// search takes it if it still needs that page.
    fn take_search_text(&self, page: usize, text: Option<&pdfcraft_render::PageText>) {
        let picked = {
            let mut guard = self.search.borrow_mut();
            let Some(results) = guard.as_mut() else {
                return;
            };
            if results.hits(page).is_some() {
                return;
            }
            let (hits, anchors) = text.map_or_else(
                || (Vec::new(), Vec::new()),
                |t| {
                    search::page_hits_opts(
                        t,
                        &results.query,
                        results.case_sensitive,
                        results.whole_words,
                    )
                },
            );
            results.set_page_with_anchors(page, hits, anchors);
            if !results.pending()
                && let Some(started) = self.search_started.take()
            {
                eprintln!(
                    "redsnout-editor: searched {} pages for \"{}\": {} matches in {} ms",
                    self.page_count(),
                    results.query,
                    results.count(),
                    started.elapsed().as_millis()
                );
            }
            results.pick_first()
        };
        self.redraw_page_marks(page);
        if let Some((page, i)) = picked {
            // While a paragraph is being typed into, the view stays where it is.
            if self.edit.borrow().is_none() {
                self.show_match(page, i);
            } else {
                self.redraw_page_marks(page);
            }
        }
        self.tell_search();
    }

    /// Makes match `i` of page `page` the one shown: its page becomes the current page (or
    /// spread), and the view scrolls so the match is in sight above the floating bar.
    fn show_match(&self, page: usize, i: usize) {
        let Some(area) = self
            .search
            .borrow()
            .as_ref()
            .and_then(|r| r.hits(page)?.get(i).and_then(hit_bounds))
        else {
            return;
        };
        self.reveal_area(page, area);
        self.redraw_page_marks(page);
        self.request_pages();
        self.tell_view();
    }

    /// Brings the box `area` (points) of page `page` into sight: its page becomes the current
    /// page (or spread) where only one is shown, and the view scrolls to it.
    fn reveal_area(&self, page: usize, area: [f64; 4]) {
        let mode = self.mode.get();
        if mode != ViewMode::Scroll {
            let start = spread_start(page, mode);
            if start != self.current.get() {
                self.current.set(start);
                self.layout();
                self.tell_view();
            }
        }
        self.reveal
            .set(Some((page, area, Instant::now() + REVEAL_TIME)));
        self.apply_reveal();
    }

    /// Scrolls the match being gone to into sight. The scroll bars may not know the pages' new
    /// sizes yet (after a change of page in the single or double view); then it is tried again
    /// when they do, for a short while.
    fn apply_reveal(&self) {
        let Some((page, area, until)) = self.reveal.get() else {
            return;
        };
        if Instant::now() > until {
            self.reveal.set(None);
            return;
        }
        let mode = self.mode.get();
        let per_point = PX_PER_POINT * self.factor.get();
        let gap = f64::from(GAP);
        // The match in the column's pixels, worked out the way `layout` sizes the pages.
        let place = {
            let Ok(guard) = self.doc.try_borrow() else {
                return;
            };
            let Some(doc) = guard.as_ref() else { return };
            let Some(p) = doc.pages.get(page) else { return };
            let width = |q: &Page| (q.width_pt * per_point).round().max(1.0);
            let (x, y) = match mode {
                // The page is centred in a row as wide as the window, or as wide as itself when
                // it is wider (see `layout`). Centred in the widest page of the document, as it
                // was worked out here, a page of a book with a wider spread somewhere was
                // thought to be hundreds of pixels to the right, and each edit scrolled there.
                ViewMode::Scroll => {
                    let row_least = (self.scroller.hadjustment().page_size() - 2.0 * gap).max(0.0);
                    let row = row_least.max(width(p));
                    (gap + (row - width(p)) / 2.0, p.top)
                }
                ViewMode::Single => (gap, gap),
                ViewMode::Double => {
                    let start = spread_start(page, mode);
                    let left = if page > start {
                        width(&doc.pages[start]) + gap
                    } else {
                        0.0
                    };
                    (gap + left, gap)
                }
            };
            [
                x + area[0] * per_point,
                y + area[1] * per_point,
                x + area[2] * per_point,
                y + area[3] * per_point,
            ]
        };
        let (h, v) = (self.scroller.hadjustment(), self.scroller.vadjustment());
        let room = v.page_size() - f64::from(self.bottom_inset.get());
        let v_target = into_view(v.value(), room, place[1], place[3], 1.0 / 3.0);
        let h_target = into_view(h.value(), h.page_size(), place[0], place[2], 0.5);
        let reachable =
            |a: &gtk::Adjustment, t: f64| t >= a.lower() && t <= a.upper() - a.page_size() + 0.5;
        let done = reachable(&v, v_target) && reachable(&h, h_target);
        // What is brought into sight may lie below its page's foot (a caret in text that ran
        // past the page): then where the view comes to decides the current page. Kept on that
        // page, the counter read "2 / 10" with page 10 in sight after a long paste.
        let on_its_page = self
            .doc
            .try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref()?.pages.get(page).map(|p| p.height_pt))
            .is_some_and(|height| area[1] < height && area[3] > 0.0);
        if mode == ViewMode::Scroll {
            // The match's page is the current page until the view is scrolled some other way.
            self.jump.set(on_its_page.then_some((page, v.value())));
        }
        self.scroll_to(v_target);
        h.set_value(h_target);
        if done {
            self.reveal.set(None);
        }
    }

    fn redraw_marks(&self) {
        if let Some(doc) = self.doc.borrow().as_ref() {
            doc.pages.iter().for_each(|p| p.marks.queue_draw());
        }
    }

    fn redraw_page_marks(&self, page: usize) {
        if let Some(p) = self.doc.borrow().as_ref().and_then(|d| d.pages.get(page)) {
            p.marks.queue_draw();
        }
    }

    /// Draws the search's marks on page `index` (`width_pt` points wide).
    fn draw_marks(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let _t = trace::timed("draw marks layer");
        self.draw_grid(index, width_pt, area, cr);
        self.draw_drop_preview(index, width_pt, area, cr);
        self.draw_text_box_drag(index, width_pt, area, cr);
        self.draw_shape_drag(index, width_pt, area, cr);
        self.draw_span(index, width_pt, area, cr);
        let guard = self.search.borrow();
        let Some(results) = guard.as_ref() else {
            return;
        };
        let Some(hits) = results.hits(index).filter(|h| !h.is_empty()) else {
            return;
        };
        let per_point = f64::from(area.width()) / width_pt;
        let current = results.current().filter(|c| c.0 == index).map(|c| c.1);
        for (i, hit) in hits.iter().enumerate() {
            let (fill, edge, line) = if current == Some(i) {
                (ACTIVE_FILL, ACTIVE_EDGE, 2.0)
            } else {
                (MARK_FILL, MARK_EDGE, 1.0)
            };
            for &[x0, y0, x1, y1] in hit {
                let (x, y) = (x0 * per_point, y0 * per_point);
                let (w, h) = ((x1 - x0) * per_point, (y1 - y0) * per_point);
                cr.rectangle(x, y, w, h);
                cr.set_source_rgba(fill[0], fill[1], fill[2], fill[3]);
                let _ = cr.fill();
                cr.rectangle(
                    x + line / 2.0,
                    y + line / 2.0,
                    (w - line).max(0.0),
                    (h - line).max(0.0),
                );
                cr.set_line_width(line);
                cr.set_source_rgba(edge[0], edge[1], edge[2], edge[3]);
                let _ = cr.stroke();
            }
        }
    }

    /// Page `page` changed (an edit, undo or redo): its search matches are looked for again,
    /// and the page-change callback hears of it.
    fn page_edited(&self, page: usize) {
        let _t = trace::timed("page_edited (search, side panel)");
        if let Some(results) = self.search.borrow_mut().as_mut() {
            results.forget(page);
        }
        self.redraw_page_marks(page);
        self.tell_search();
        for f in self.on_page_changed.borrow().iter() {
            f(page);
        }
    }

    /// A new document (or none): the search, the thumbnails asked for and a match being gone
    /// to belong to the old one.
    fn forget_document(&self) {
        self.forget_objects();
        self.outside.replace(None);
        self.painting.set(false);
        self.copied.replace(None);
        self.link_due.take();
        self.search.replace(None);
        self.search_started.set(None);
        self.thumbs.borrow_mut().clear();
        self.reveal.set(None);
        self.tell_search();
    }

    /// The open document's table of contents (its bookmarks), in reading order, each with its
    /// nesting depth (0 at the top), title and page (from 0). Bookmarks that go to no page of
    /// the document are left out. Empty when the document has none or none is open.
    pub fn outline(&self) -> Vec<OutlineEntry> {
        let guard = self.doc.borrow();
        let Some(doc) = guard.as_ref() else {
            return Vec::new();
        };
        doc.session
            .get(doc.id)
            .map(|d| search::flatten_outline(&d.info.outline, doc.pages.len()))
            .unwrap_or_default()
    }

    /// Asks for small pictures of `pages`, `width` device pixels wide (multiply by the screen's
    /// scale factor for sharp pictures). Replaces the previous request: pictures asked for
    /// before and not listed again are not drawn. Each arrives once through the thumbnail
    /// callback; ask for a page again after the page-change callback names it. Drawn in the
    /// background after the pages on screen.
    pub fn request_thumbnails(&self, pages: &[usize], width: i32) {
        let wanted: Vec<(usize, f32)> = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let mut wanted: Vec<(usize, f32)> = Vec::with_capacity(pages.len());
            for &page in pages {
                if let Some(p) = doc.pages.get(page)
                    && !wanted.iter().any(|w| w.0 == page)
                {
                    wanted.push((page, (f64::from(width.max(1)) / p.width_pt) as f32));
                }
            }
            wanted
        };
        self.thumbs.replace(wanted);
        self.request_pages();
    }

    /// Like `request_thumbnails`, but each page with its own width in device pixels: the
    /// arranger asks for the page the pointer rests on larger than the others, in the same
    /// request. Drawn in the order given.
    pub fn request_thumbnails_sized(&self, pages: &[(usize, i32)]) {
        let wanted: Vec<(usize, f32)> = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let mut wanted: Vec<(usize, f32)> = Vec::with_capacity(pages.len());
            for &(page, width) in pages {
                if let Some(p) = doc.pages.get(page) {
                    let entry = (page, (f64::from(width.max(1)) / p.width_pt) as f32);
                    if !wanted.contains(&entry) {
                        wanted.push(entry);
                    }
                }
            }
            wanted
        };
        self.thumbs.replace(wanted);
        self.request_pages();
    }

    /// Calls `f` with a page's number and its picture when a thumbnail asked for is drawn.
    pub fn connect_thumbnail(&self, f: impl Fn(usize, &gdk::Texture) + 'static) {
        self.on_thumbnail.borrow_mut().push(Box::new(f));
    }

    /// Calls `f` with a page's number (from 0) after an edit, undo or redo changed that page;
    /// after undo and redo it is called for every page.
    pub fn connect_page_changed(&self, f: impl Fn(usize) + 'static) {
        self.on_page_changed.borrow_mut().push(Box::new(f));
    }

    /// Hands a drawn thumbnail to its callback, if it is still wanted.
    fn deliver_thumbnail(&self, result: RenderedPage) {
        let (page, scale) = (result.request.page, result.request.scale);
        let wanted = {
            let mut thumbs = self.thumbs.borrow_mut();
            let at = thumbs.iter().position(|&w| w == (page, scale));
            at.map(|i| thumbs.remove(i)).is_some()
        };
        if !wanted {
            return;
        }
        if let Some(error) = &result.error {
            eprintln!(
                "redsnout-editor: thumbnail of page {} not drawn: {error}",
                page + 1
            );
            return;
        }
        let texture = texture_of(result);
        for f in self.on_thumbnail.borrow().iter() {
            f(page, &texture);
        }
    }

    /// Device pixels per point for sharp pictures on this screen at the zoom in use.
    fn device_scale(&self) -> f64 {
        let screen = self
            .scroller
            .native()
            .and_then(|n| n.surface())
            .map_or_else(|| f64::from(self.scroller.scale_factor()), |s| s.scale());
        PX_PER_POINT * self.factor.get() * screen.max(1.0)
    }

    /// The pages on screen: in the scrolling view those overlapping the window, otherwise
    /// the current page or spread.
    fn shown(&self, doc: &OpenDoc) -> Range<usize> {
        let count = doc.pages.len();
        match self.mode.get() {
            ViewMode::Scroll => {
                let adjustment = self.scroller.vadjustment();
                let top = adjustment.value();
                let spans: Vec<(f64, f64)> = doc.pages.iter().map(|p| (p.top, p.height)).collect();
                visible_pages(&spans, top, top + adjustment.page_size().max(1.0))
            }
            mode => spread(self.current.get(), count, mode),
        }
    }

    /// Tells the engine which pages to draw now, and lets go of pictures far off screen.
    fn request_pages(&self) {
        let _t = trace::timed("request_pages");
        let device = self.device_scale();
        let text_page = self
            .edit
            .borrow()
            .as_ref()
            .filter(|e| e.text_wanted)
            .map(|e| e.page);
        let mut to_clear = Vec::new();
        let pending = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else { return };
            let largest = largest_area(&doc.pages);
            let mut scale = render_scale(device, largest);
            // While a zoom by hand goes on, the pictures there are only stretched, and a page
            // without one is drawn at no more than the size it had before (a quick zoom out
            // from 500 % must not draw twenty pages at 500 %). It is drawn sharp once the zoom
            // rests.
            let hand_zoom = self.hand_zoom.active.get() && doc.scale > 0.0;
            if hand_zoom {
                scale = scale.min(doc.scale);
            } else if doc.scale != scale {
                doc.scale = scale;
                doc.pages.iter_mut().for_each(|p| p.drawn = false);
            }
            let (ahead, keep) = reach(largest * f64::from(scale).powi(2) * 4.0);
            let count = doc.pages.len();
            let visible = self.shown(doc);
            let kept = widen(&visible, keep, count);
            for (i, page) in doc.pages.iter_mut().enumerate() {
                if !kept.contains(&i) && page.picture.paintable().is_some() {
                    page.drawn = false;
                    to_clear.push(page.picture.clone());
                }
                // A page that left the screen half drawn is drawn whole when its turn comes.
                if !visible.contains(&i) {
                    page.parts = None;
                }
            }
            // First the letters of the page being typed into: they are quick to read, and the
            // cursor and the page's new picture wait for them.
            let mut requests: Vec<RenderRequest> = Vec::new();
            if let Some(page) = text_page {
                requests.push(RenderRequest {
                    page,
                    scale,
                    kind: RequestKind::Text,
                    ..Default::default()
                });
            }
            // Then the pages: those on screen in parts (every drawing thread works on the same
            // page, so it is there several times sooner), those around them whole (less work in
            // all, and nobody is waiting for them).
            let (epoch, threads) = (doc.epoch, drawing_threads());
            for i in wanted_order(&visible, ahead, count) {
                let page = &mut doc.pages[i];
                if page.drawn || (hand_zoom && page.picture.paintable().is_some()) {
                    page.parts = None;
                    continue;
                }
                let (w_pt, h_pt) = (page.width_pt as f32, page.height_pt as f32);
                let in_parts = visible.contains(&i)
                    && !hand_zoom
                    && threads > 1
                    && pdfcraft_render::effective_scale(w_pt, h_pt, scale) == scale;
                if !in_parts {
                    page.parts = None;
                    requests.push(RenderRequest {
                        page: i,
                        scale,
                        ..Default::default()
                    });
                    continue;
                }
                let parts = match &mut page.parts {
                    Some(parts) if parts.scale == scale && parts.epoch == epoch => parts,
                    parts => parts.insert(Parts::new(
                        scale,
                        epoch,
                        pdfcraft_render::device_pixels(w_pt, scale),
                        pdfcraft_render::device_pixels(h_pt, scale),
                        threads,
                    )),
                };
                requests.extend(
                    parts
                        .tiles
                        .iter()
                        .zip(&parts.got)
                        .filter(|(_, got)| !**got)
                        .map(|(tile, _)| RenderRequest {
                            page: i,
                            scale,
                            tile: Some(*tile),
                            tag: PART_TAG | (epoch & (PART_TAG - 1)),
                            ..Default::default()
                        }),
                );
            }
            // The letters of the pages the selection across paragraphs starts and ends on.
            if let Some(span) = self.span.borrow().as_ref() {
                let mut pages = span.needs_letters();
                if let Some((page, _, _)) = self.span_wanted.get()
                    && !span.has_letters(page)
                    && !pages.contains(&page)
                {
                    pages.push(page);
                }
                requests.extend(pages.into_iter().map(|page| RenderRequest {
                    page,
                    scale,
                    kind: RequestKind::Text,
                    tag: SPAN_TAG | self.span_gen.get(),
                    ..Default::default()
                }));
            }
            // The letters of a page clicked on where no paragraph is.
            if let Some((page, ..)) = self.text_probe.get() {
                requests.push(RenderRequest {
                    page,
                    scale,
                    kind: RequestKind::Text,
                    tag: PROBE_TAG,
                    ..Default::default()
                });
            }
            // After the pages on screen and the edited page's text: the thumbnails asked for,
            // then the texts the search still needs.
            requests.extend(
                self.thumbs
                    .borrow()
                    .iter()
                    .map(|&(page, scale)| RenderRequest {
                        page,
                        scale,
                        tag: THUMB_TAG,
                        preview: true,
                        ..Default::default()
                    }),
            );
            if let Some(results) = self.search.borrow().as_ref() {
                requests.extend(
                    results
                        .wanted()
                        .into_iter()
                        .filter(|&page| Some(page) != text_page)
                        .map(|page| RenderRequest {
                            page,
                            scale,
                            kind: RequestKind::Text,
                            ..Default::default()
                        }),
                );
            }
            let pending = !requests.is_empty();
            if let Some(d) = doc.session.get(doc.id) {
                d.renderer.set_queue(requests);
            }
            pending
        };
        for picture in to_clear {
            picture.set_paintable(None::<&gdk::Paintable>);
        }
        if pending {
            self.start_pump();
        }
    }

    /// Collects finished pages from the engine every few milliseconds while any are due (a
    /// typed letter shows as soon as its page is drawn, not at the next of 60 looks a second).
    fn start_pump(&self) {
        if self.pumping.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(4), move || {
            let Some(view) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if view.collect_pages() {
                glib::ControlFlow::Continue
            } else {
                view.pumping.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    /// Puts finished pages on screen. Returns whether pages are still being drawn.
    fn collect_pages(&self) -> bool {
        let _t = trace::timed("collect_pages");
        let mut finished: Vec<(gtk::Picture, RenderedPage)> = Vec::new();
        let mut edited: Option<(gtk::Picture, RenderedPage)> = None;
        let edited_page = self.edit.borrow().as_ref().map(|e| e.page);
        let mut texts = Vec::new();
        let mut thumbnails = Vec::new();
        let still_waiting = {
            let mut guard = self.doc.borrow_mut();
            let Some(doc) = guard.as_mut() else {
                return false;
            };
            let Some(d) = doc.session.get(doc.id) else {
                return false;
            };
            while let Some(result) = d.renderer.try_recv() {
                if result.request.tag == THUMB_TAG {
                    thumbnails.push(result);
                    continue;
                }
                if result.request.kind == RequestKind::Text {
                    if let Some(error) = &result.error {
                        eprintln!(
                            "redsnout-editor: no text for page {}: {error}",
                            result.request.page + 1
                        );
                    }
                    texts.push((result.request.page, result.text, result.request.tag));
                    continue;
                }
                let Some(page) = doc.pages.get_mut(result.request.page) else {
                    continue;
                };
                if result.request.scale != doc.scale {
                    // A page drawn smaller during a zoom by hand: shown, stretched, until it
                    // is drawn sharp.
                    if result.request.tile.is_none()
                        && result.request.tag == 0
                        && page.picture.paintable().is_none()
                    {
                        finished.push((page.picture.clone(), result));
                    }
                    continue;
                }
                // A part of a page's picture: the picture is shown once all of them are here.
                let result = if result.request.tile.is_some() {
                    if result.request.tag != PART_TAG | (doc.epoch & (PART_TAG - 1)) {
                        continue;
                    }
                    let whole = page
                        .parts
                        .as_mut()
                        .filter(|p| p.scale == result.request.scale && p.epoch == doc.epoch)
                        .and_then(|parts| parts.take(result));
                    let Some(whole) = whole else { continue };
                    page.parts = None;
                    whole
                } else {
                    result
                };
                page.drawn = true;
                if Some(result.request.page) == edited_page {
                    edited = Some((page.picture.clone(), result));
                } else {
                    finished.push((page.picture.clone(), result));
                }
            }
            self.pages_undrawn(doc)
        };
        for (picture, result) in finished {
            show_result(&picture, result);
        }
        if let Some((picture, result)) = edited {
            self.show_edited(&picture, result);
        }
        for (page, text, tag) in texts {
            if tag == PROBE_TAG {
                self.take_probe_text(page, text.as_deref());
                continue;
            }
            if tag & SPAN_TAG != 0 {
                if tag == SPAN_TAG | self.span_gen.get() {
                    self.take_span_text(page, text.as_deref());
                }
                continue;
            }
            if let Some(text) = &text {
                self.take_text(page, text);
            }
            self.take_search_text(page, text.as_deref());
        }
        for result in thumbnails {
            self.deliver_thumbnail(result);
        }
        // The letters just taken may have moved the view (to the caret, far from the pages
        // asked for before), and with it the pages wanted: asked for again while this very call
        // was finishing the pump, which then must not stop.
        let moved_on = self
            .doc
            .try_borrow()
            .ok()
            .is_some_and(|guard| guard.as_ref().is_some_and(|doc| self.pages_undrawn(doc)));
        let text_due = self.edit.borrow().as_ref().is_some_and(|e| e.text_wanted);
        let search_due = self.search.borrow().as_ref().is_some_and(Results::pending);
        let thumbs_due = !self.thumbs.borrow().is_empty();
        let span_due = self
            .span
            .borrow()
            .as_ref()
            .is_some_and(|s| !s.needs_letters().is_empty());
        let probe_due = self.text_probe.get().is_some();
        self.watch_page_in_view();
        still_waiting || moved_on || text_due || search_due || thumbs_due || span_due || probe_due
    }

    /// Whether the page in view has no picture yet (not even one drawn at another zoom).
    fn page_in_view_blank(&self) -> bool {
        let page = self.current_page();
        self.doc.try_borrow().ok().is_some_and(|guard| {
            guard
                .as_ref()
                .and_then(|doc| doc.pages.get(page))
                .is_some_and(|p| !p.drawn && p.picture.paintable().is_none())
        })
    }

    /// Shows the page spinner while the page in view has no picture, from 400 milliseconds on
    /// (a page drawn sooner shows none), and takes it away once the picture is there.
    fn watch_page_in_view(&self) {
        if !self.page_in_view_blank() {
            self.page_spinner.set_visible(false);
            return;
        }
        if self.page_spinner.is_visible() || self.page_spinner_due.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || {
            if let Some(view) = me.upgrade() {
                view.page_spinner_due.set(false);
                view.page_spinner.set_visible(view.page_in_view_blank());
            }
        });
    }

    /// Whether a page on screen, or one of those drawn ahead of the view, is not drawn yet.
    fn pages_undrawn(&self, doc: &OpenDoc) -> bool {
        let (ahead, _) = reach(largest_area(&doc.pages) * f64::from(doc.scale).powi(2) * 4.0);
        let visible = self.shown(doc);
        wanted_order(&visible, ahead, doc.pages.len())
            .into_iter()
            .any(|i| !doc.pages[i].drawn)
    }

    /// The letters of page `page` arrived for the text selected across paragraphs (`None`: the
    /// engine could not read them). A point the selection was waiting to end at is taken now.
    fn take_span_text(&self, page: usize, text: Option<&pdfcraft_render::PageText>) {
        let letters = text.map(page_letters).unwrap_or_default();
        match self.span.borrow_mut().as_mut() {
            Some(span) if span.has_page(page) => span.set_letters(page, &letters),
            _ => return,
        }
        match self.span_wanted.take() {
            Some((index, px, py)) => self.span_point(index, px, py),
            None => self.span_moved(false),
        }
    }
}

impl PageView {
    /// Whether a picture is selected (the Remove picture button follows this).
    pub fn picture_selected(&self) -> bool {
        self.picture.borrow().is_some()
    }

    /// For a selected added picture, how it sits with the page's text: on top (Bring to Front),
    /// with the text moved below it (Move Text Below) or flowing around it (Wrap Text Around).
    /// `None` with no added picture selected: a picture that was in the file has no choice (its
    /// text was laid out around it already).
    pub fn picture_wrap(&self) -> Option<PictureWrap> {
        let (page, index) = self.selected_added()?;
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        Some(match doc.reflow.get(&page) {
            Some(w) if w.around.contains(&index) => PictureWrap::Below,
            Some(w) if w.beside.contains(&index) => PictureWrap::Around,
            _ => PictureWrap::Front,
        })
    }

    /// The page and index of the selected picture, when it is an added one.
    fn selected_added(&self) -> Option<(usize, usize)> {
        match self.picture.borrow().as_ref()? {
            Selected {
                page,
                which: Which::Added(index),
                ..
            } => Some((*page, *index)),
            _ => None,
        }
    }

    /// The selected added picture sits with the text as `mode` says: the page's text goes back
    /// to where it was before any picture made room on it, then makes room as the pictures ask.
    /// One undo step; a page that can't make room says why.
    pub fn set_picture_wrap(&self, mode: PictureWrap) {
        let Some((page, index)) = self.selected_added() else {
            return;
        };
        if self.picture_wrap() == Some(mode) {
            return;
        }
        let wrapped = match self.wrapped_as(page, index, mode) {
            Ok(w) => w,
            Err(e) => {
                self.report(&e);
                self.changed();
                return;
            }
        };
        let edit = wrapped.edit(page, None);
        if self.apply_picture_edit(page, edit) {
            self.set_reflow(page, wrapped);
            self.flow_after_picture(page);
        }
        self.changed();
    }

    /// How the text of `page` makes room when the added picture `index` sits with it as `mode`
    /// says and the others as they do.
    fn wrapped_as(&self, page: usize, index: usize, mode: PictureWrap) -> Result<Wrapped, String> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref().ok_or("the document is gone")?;
        let mut wrapped = match doc.reflow.get(&page) {
            Some(w) => w.clone(),
            None => Wrapped {
                base: TextBase::Kept(
                    doc.session
                        .get(doc.id)
                        .ok_or("the document is gone")?
                        .page_layout(page)?,
                ),
                around: Default::default(),
                beside: Default::default(),
            },
        };
        wrapped.around.remove(&index);
        wrapped.beside.remove(&index);
        match mode {
            PictureWrap::Front => {}
            PictureWrap::Below => {
                wrapped.around.insert(index);
            }
            PictureWrap::Around => {
                wrapped.beside.insert(index);
            }
        }
        Ok(wrapped)
    }

    /// Page `page`'s text makes room as `wrapped` says now (for no picture: none of it).
    fn set_reflow(&self, page: usize, mut wrapped: Wrapped) {
        if matches!(wrapped.base, TextBase::Around(_)) {
            wrapped.base = TextBase::Around(wrapped.pictures());
        }
        if let Some(doc) = self.doc.borrow_mut().as_mut() {
            if wrapped.around.is_empty() && wrapped.beside.is_empty() {
                doc.reflow.remove(&page);
            } else {
                doc.reflow.insert(page, wrapped);
            }
        }
    }

    /// The text of `page` makes room for the added picture `index`: how it does so.
    fn wrapped_around(&self, page: usize, index: usize) -> Option<Wrapped> {
        let guard = self.doc.borrow();
        let w = guard.as_ref()?.reflow.get(&page)?;
        w.has(index).then(|| w.clone())
    }

    /// What printing draws: the document as it is now, unsaved changes included (as the engine
    /// writes it), how the page view draws it (its password and view settings), its name and
    /// each page's size in points. An error in plain words when it cannot be printed.
    pub fn print_source(&self) -> Result<crate::print::Source, String> {
        self.release_held_steps(true);
        self.pull_on_pause();
        self.flush_draft();
        let guard = self.doc.borrow();
        let doc = guard.as_ref().ok_or("No document is open.")?;
        let d = doc.session.get(doc.id).ok_or("No document is open.")?;
        if !d.allows_printing() {
            return Err("This document does not allow printing.".to_owned());
        }
        let bytes = doc
            .session
            .save_bytes(doc.id)
            .map_err(|e| in_plain_words(&e.to_string()))?;
        let config = doc
            .session
            .render_config(doc.id)
            .ok_or("No document is open.")?;
        Ok(crate::print::Source {
            bytes,
            config,
            name: d.name.clone(),
            sizes: doc
                .pages
                .iter()
                .map(|p| (p.width_pt, p.height_pt))
                .collect(),
        })
    }

    /// Whether a document is open.
    pub fn has_document(&self) -> bool {
        self.doc.borrow().is_some()
    }

    /// A document is open whose content may be changed: one whose security settings forbid
    /// changes (or that the engine can only show) may not.
    pub fn may_change(&self) -> bool {
        self.doc.borrow().as_ref().is_some_and(|doc| {
            doc.session
                .get(doc.id)
                .is_some_and(|d| d.allows_modification())
        })
    }

    /// Screen pixels per point on page `index`.
    fn per_point(&self, index: usize) -> Option<f64> {
        let guard = self.doc.borrow();
        let page = guard.as_ref()?.pages.get(index)?;
        let per_point = f64::from(page.overlay.width()) / page.width_pt;
        (per_point > 0.0).then_some(per_point)
    }

    /// The part of page `index` that is on screen, in points (y down).
    fn visible_part(&self, index: usize) -> Option<[f64; 4]> {
        let per_point = self.per_point(index)?;
        let overlay = self
            .doc
            .borrow()
            .as_ref()?
            .pages
            .get(index)?
            .overlay
            .clone();
        let bounds = overlay.compute_bounds(&self.scroller)?;
        let width = f64::from(self.scroller.width());
        let height = f64::from(self.scroller.height() - self.bottom_inset.get());
        let (x, y) = (f64::from(bounds.x()), f64::from(bounds.y()));
        let rect = [
            (-x).max(0.0),
            (-y).max(0.0),
            (width - x).min(f64::from(bounds.width())),
            (height - y).min(f64::from(bounds.height())),
        ];
        (rect[2] > rect[0] && rect[3] > rect[1]).then(|| rect.map(|v| v / per_point))
    }

    /// Puts the picture in `bytes` (a file, named `name`) on the current page: at its own size
    /// but at most half the page's width, in the middle of what is on screen. It is selected.
    pub fn add_picture(&self, name: &str, bytes: Vec<u8>) {
        self.add_picture_at(name, bytes, None);
    }

    /// [`Self::add_picture`]; with `at`, the picture goes on that page in that box (as shown, in
    /// points) when it fits the page, or where it fits nearest.
    pub(super) fn add_picture_at(&self, name: &str, bytes: Vec<u8>, at: Option<(usize, [f64; 4])>) {
        self.flush_draft();
        let typed_at = self.edit.borrow().as_ref().map(|e| TypedAt {
            page: e.page,
            near_y: e.near_y,
            cursor: e.draft.cursor.min(e.good.text.len()),
            text: e.good.text.clone(),
        });
        self.set_object_mode(false);
        self.stop_editing();
        self.clear_picture();
        let page = at.map_or_else(|| self.current_page(), |(page, _)| page);
        let Some((pw, ph)) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(page).map(|p| (p.width_pt, p.height_pt)))
        else {
            return;
        };
        let Some((w, h)) = pdfcraft_engine::image_dimensions(&bytes) else {
            self.report(&format!("{name} is not a picture that can be placed"));
            return;
        };
        let visible = self.visible_part(page).unwrap_or([0.0, 0.0, pw, ph]);
        let rect = match at {
            Some((_, rect)) => pictures::fit_on_page(rect, (pw, ph)),
            None => pictures::placement((f64::from(w), f64::from(h)), (pw, ph), visible),
        };
        let edit = Edit::AddImage {
            page,
            rect: Some(view_to_display(rect, ph)),
            name: name.to_owned(),
            bytes: Arc::new(bytes),
        };
        if !self.apply_picture_edit(page, edit) {
            return;
        }
        let count = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.session.get(d.id))
            .map_or(0, |d| d.added().iter().filter(|a| a.page == page).count());
        if let Some(last) = count.checked_sub(1) {
            self.select_picture(Selected {
                page,
                which: Which::Added(last),
                rect,
                user: rect,
                drag: None,
            });
            self.typed_at
                .replace(typed_at.filter(|t| !t.text.is_empty()));
            self.wrap_by_default();
        }
    }

    /// The text flows around the selected picture, which was just put on its page, as one step
    /// with that. Where the text can't, the picture lies in front of it, and why is said.
    fn wrap_by_default(&self) {
        let Some((page, index)) = self.selected_added() else {
            return;
        };
        let wrapped = self.wrapped_as(page, index, PictureWrap::Around);
        let result = wrapped.and_then(|w| self.wrap_joined(page, w));
        if let Err(why) = result {
            self.report(&format!("the picture is in front of the text: {why}"));
        }
        self.flow_after_picture(page);
        self.changed();
    }

    /// The text of `page` makes room as `wrapped` says, as one step with the one before it.
    fn wrap_joined(&self, page: usize, wrapped: Wrapped) -> Result<(), String> {
        {
            let mut guard = self.doc.borrow_mut();
            let doc = guard.as_mut().ok_or("the document is gone")?;
            doc.apply(wrapped.edit(page, None), None)
                .map_err(|e| e.to_string())?;
            doc.join_last();
            if let Some(p) = doc.pages.get_mut(page) {
                p.drawn = false;
                p.boxes = None;
            }
        }
        self.set_reflow(page, wrapped);
        self.page_edited(page);
        self.request_pages();
        Ok(())
    }

    /// A picture came, went or moved on `page` and its text with it: in a document made in
    /// Redsnout Editor what no longer fits goes on to the next page, and room left is filled from it.
    fn flow_after_picture(&self, page: usize) {
        // Text the picture pushed past the page's foot goes on to the next page, in any document.
        // Room left is filled from the next page only where the page keeps its margins, as pages
        // made in Redsnout Editor do: another document's page may end early on purpose.
        if !self.keeps_margins(page) && self.overflows(page) {
            self.pushed_by_picture.borrow_mut().insert(page);
        }
        self.push_wanted(page);
        if self.keeps_margins(page) {
            self.pull_wanted(page);
        }
        self.pull_back_later();
    }

    /// Whether the text of page `page` goes past where the pages around it end.
    fn overflows(&self, page: usize) -> bool {
        self.doc.borrow().as_ref().is_some_and(|doc| {
            doc.session
                .get(doc.id)
                .is_some_and(|d| d.page_overflows(page))
        })
    }

    /// Room a picture leaves on `page` (it was taken away or moved off) is filled from the next
    /// page where the page keeps its margins, as pages made in Redsnout Editor do, or where the picture
    /// had pushed text on to the next page. Another document's page may end early on purpose:
    /// text that was never pushed away is not pulled back.
    fn pull_after_picture(&self, page: usize) {
        let pushed = self.pushed_by_picture.borrow_mut().remove(&page);
        if pushed || self.keeps_margins(page) {
            self.pull_wanted(page);
        }
    }

    /// Takes the selected picture off its page. One undo step.
    pub fn remove_picture(&self) {
        let Some((page, which)) = self.picture.borrow().as_ref().map(|s| (s.page, s.which)) else {
            return;
        };
        let cursor = self.picture_place();
        self.clear_picture();
        let edit = match which {
            Which::Added(index) => Edit::DeleteContent { page, index },
            Which::Existing(index) => Edit::EditPageImage {
                page,
                index,
                change: pdfcraft_engine::ImageEdit::Delete,
            },
        };
        // The added pictures after it count one less; the room made for it is given back.
        let reflow = self.reflow_without(page, which);
        let edit = match &reflow {
            Some((true, w)) => Edit::Batch {
                label: "Remove picture".into(),
                edits: w.edits(page, Some(edit)),
            },
            _ => edit,
        };
        if self.apply_picture_edit(page, edit) {
            if let Some((_, w)) = reflow {
                self.set_reflow(page, w);
            }
            self.pull_after_picture(page);
            self.cursor_back(cursor);
            self.pull_back_later();
        }
        // Nothing is picked now; the keys (Ctrl+V pastes a picture) still come to the page view.
        if self.cursor_layer.root().and_then(|r| r.focus()).is_none() {
            self.scroller.grab_focus();
        }
        self.changed();
    }

    /// How the text of `page` makes room once the picture `which` is gone from it (the added
    /// pictures after it count one less): whether it made room for that one, and the rest.
    fn reflow_without(&self, page: usize, which: Which) -> Option<(bool, Wrapped)> {
        let Which::Added(index) = which else {
            return None;
        };
        let guard = self.doc.borrow();
        let w = guard.as_ref()?.reflow.get(&page).cloned()?;
        let after = |set: &std::collections::BTreeSet<usize>| {
            set.iter()
                .filter(|i| **i != index)
                .map(|i| if *i > index { i - 1 } else { *i })
                .collect()
        };
        let (around, beside) = (after(&w.around), after(&w.beside));
        Some((
            w.has(index),
            Wrapped {
                around,
                beside,
                ..w
            },
        ))
    }

    /// Moves the selected picture from page `from` to page `to`, to the box `rect` there (on
    /// the page as shown): one undo step. A picture that cannot be moved soundly stays, with
    /// the reason said.
    fn move_picture_to(&self, from: usize, to: usize, rect: [f64; 4]) {
        let Some((which, old)) = self.picture.borrow().as_ref().map(|s| (s.which, s.rect)) else {
            return;
        };
        let reflow = self.reflow_without(from, which);
        let built: Result<Edit, String> = {
            let guard = self.doc.borrow();
            let Some((doc, d)) = guard
                .as_ref()
                .and_then(|doc| doc.session.get(doc.id).map(|d| (doc, d)))
            else {
                return;
            };
            let height = doc.pages.get(to).map_or(0.0, |p| p.height_pt);
            match which {
                Which::Added(index) => d
                    .added()
                    .iter()
                    .filter(|a| a.page == from)
                    .nth(index)
                    .ok_or_else(|| "the picture is no longer there".to_owned())
                    .and_then(|a| {
                        let (ext, bytes) = d.added_image_file(from, index)?;
                        let mut edits = vec![Edit::PasteContent {
                            page: to,
                            content: a.content.with_rect(view_to_display(rect, height)),
                            file: Some((format!("picture.{ext}"), Arc::new(bytes))),
                        }];
                        let gone = Edit::DeleteContent { page: from, index };
                        match &reflow {
                            Some((true, w)) => edits.extend(w.edits(from, Some(gone))),
                            _ => edits.push(gone),
                        }
                        Ok(Edit::Batch {
                            label: "Move picture".into(),
                            edits,
                        })
                    }),
                Which::Existing(index) => {
                    let target = pdfcraft_engine::ObjectTarget {
                        kind: pdfcraft_engine::ObjectKind::Image,
                        index,
                    };
                    d.copy_objects(from, &[target])
                        .map_err(|e| e.to_string())
                        .and_then(|clip| {
                            let a = d.measurement_to_user(to, [rect[0], rect[1]])?;
                            let b = d.measurement_to_user(to, [rect[2], rect[3]])?;
                            let want = pictures::normalized([a[0], a[1], b[0], b[1]]);
                            let have = clip.rect();
                            let differs = |x: f64, y: f64| (x - y).abs() > 0.5;
                            if differs(want[2] - want[0], have[2] - have[0])
                                || differs(want[3] - want[1], have[3] - have[1])
                            {
                                let shrunk = differs(rect[2] - rect[0], old[2] - old[0])
                                    || differs(rect[3] - rect[1], old[3] - old[1]);
                                return Err(if shrunk {
                                    "this picture is larger than that page, and a picture that was in the file can only be moved at its own size"
                                } else {
                                    "that page is turned or scaled differently, so the picture cannot be moved there"
                                }
                                .to_owned());
                            }
                            Ok(Edit::Batch {
                                label: "Move picture".into(),
                                edits: vec![
                                    Edit::PasteObjects {
                                        page: to,
                                        clip: Arc::new(clip),
                                        offset: [want[0] - have[0], want[1] - have[1]],
                                    },
                                    Edit::EditPageImage {
                                        page: from,
                                        index,
                                        change: pdfcraft_engine::ImageEdit::Delete,
                                    },
                                ],
                            })
                        })
                }
            }
        };
        let edit = match built {
            Ok(edit) => edit,
            Err(why) => {
                self.report(&format!(
                    "the picture is not moved to page {}: {why}",
                    to + 1
                ));
                self.redraw_cursor_layer();
                return;
            }
        };
        if !self.apply_pictures_edit(&[from, to], edit) {
            self.redraw_cursor_layer();
            return;
        }
        let mode = match reflow {
            Some((true, w)) => {
                let mode = self.picture_wrap();
                self.set_reflow(from, w);
                mode
            }
            _ => None,
        };
        if matches!(which, Which::Existing(_))
            && let Some(doc) = self.doc.borrow_mut().as_mut()
        {
            // The picture is part of what the pages themselves draw.
            doc.rebase(from);
            doc.rebase(to);
        }
        self.select_moved(which, to, rect);
        // The text makes room for it on its new page as it did on the old one.
        if let (Some(mode), Some((page, index))) = (mode, self.selected_added()) {
            let result = self
                .wrapped_as(page, index, mode)
                .and_then(|w| self.wrap_joined(page, w));
            if let Err(why) = result {
                self.report(&format!("the picture is in front of the text: {why}"));
            }
            self.flow_after_picture(page);
            // The page it left has room now.
            self.pull_after_picture(from);
            self.changed();
        }
    }

    /// Selects the picture just moved onto page `to` (to `rect` there).
    fn select_moved(&self, which: Which, to: usize, rect: [f64; 4]) {
        let selected = match which {
            Which::Added(_) => {
                let count = self
                    .doc
                    .borrow()
                    .as_ref()
                    .and_then(|d| d.session.get(d.id))
                    .map_or(0, |d| d.added().iter().filter(|a| a.page == to).count());
                count.checked_sub(1).map(|last| Selected {
                    page: to,
                    which: Which::Added(last),
                    rect,
                    user: rect,
                    drag: None,
                })
            }
            Which::Existing(_) => {
                let mut best: Option<(f64, Selected)> = None;
                for ((w, user), view) in self.picture_candidates(to) {
                    if !matches!(w, Which::Existing(_)) {
                        continue;
                    }
                    let miss: f64 = view.iter().zip(rect).map(|(a, b)| (a - b).abs()).sum();
                    if best.as_ref().is_none_or(|(m, _)| miss <= *m) {
                        best = Some((
                            miss,
                            Selected {
                                page: to,
                                which: w,
                                rect: view,
                                user,
                                drag: None,
                            },
                        ));
                    }
                }
                best.filter(|(m, _)| *m < 4.0).map(|(_, s)| s)
            }
        };
        match selected {
            Some(s) => self.select_picture(s),
            None => {
                self.clear_picture();
                self.changed();
            }
        }
    }

    /// Runs an edit on a page and draws the page again. Gives whether it worked (a failure is
    /// reported).
    fn apply_picture_edit(&self, page: usize, edit: Edit) -> bool {
        self.apply_pictures_edit(&[page], edit)
    }

    /// [`Self::apply_picture_edit`] for an edit that changes several pages.
    fn apply_pictures_edit(&self, pages: &[usize], edit: Edit) -> bool {
        let result = self.try_pictures_edit(pages, edit);
        if let Err(e) = &result {
            self.report(e);
        }
        result.is_ok()
    }

    /// [`Self::apply_pictures_edit`], giving why it did not work instead of reporting it.
    fn try_pictures_edit(&self, pages: &[usize], edit: Edit) -> Result<(), String> {
        let started = Instant::now();
        let result = {
            let mut guard = self.doc.borrow_mut();
            let doc = guard.as_mut().ok_or("the document is gone")?;
            let result = doc.apply(edit, None);
            if result.is_ok() {
                for page in pages {
                    if let Some(p) = doc.pages.get_mut(*page) {
                        p.drawn = false;
                        p.boxes = None;
                    }
                }
            }
            result
        };
        result.map_err(|e| e.to_string())?;
        eprintln!(
            "redsnout-editor: a change to the pictures of page {} took {} ms",
            pages.first().map_or(0, |p| p + 1),
            started.elapsed().as_millis()
        );
        for page in pages {
            self.page_edited(*page);
        }
        self.request_pages();
        self.changed();
        Ok(())
    }

    /// Selects a picture: its frame is drawn and the keys (Delete, Escape) come to it.
    fn select_picture(&self, selected: Selected) {
        let Some(overlay) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(selected.page).map(|p| p.overlay.clone()))
        else {
            return;
        };
        self.clear_picture();
        self.picture.replace(Some(selected));
        self.fit_cursor_layer();
        overlay.add_overlay(&self.cursor_layer);
        self.cursor_layer.grab_focus();
        self.cursor_layer.queue_draw();
        self.changed();
    }

    /// The drawn shape of page `index` at (px, py) points: the smallest one there. A straight
    /// line counts a few points around it. One over most of the page, or one with a paragraph
    /// inside it, is a background and is left out.
    fn drawing_at(&self, index: usize, px: f64, py: f64) -> Option<Drawing> {
        /// A shape is hit this many points around its box.
        const AROUND: f64 = 3.0;
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let size = doc.pages.get(index).map(|p| (p.width_pt, p.height_pt))?;
        let d = doc.session.get(doc.id)?;
        let area = |r: [f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
        let started = Instant::now();
        let drawings = d.page_drawings(index);
        eprintln!(
            "redsnout-editor: found {} drawn shapes on page {} in {} ms",
            drawings.len(),
            index + 1,
            started.elapsed().as_millis()
        );
        let map = if drawings.is_empty() {
            None
        } else {
            ViewMap::of(d, index)
        };
        // A shape with a paragraph inside it is a panel or a frame behind text (the text area's
        // box on page 1 of test 12, a table's cell): a click in its blank part picked a frame
        // as large as the text area, which nothing showed being dragged.
        let paragraphs: Vec<[f64; 4]> = match map {
            Some(map) => d
                .text_blocks(index)
                .iter()
                .filter(|b| !b.text.trim().is_empty())
                .map(|b| map.rect(b.rect))
                .collect(),
            None => Vec::new(),
        };
        let holds_text = |r: [f64; 4]| {
            paragraphs
                .iter()
                .any(|t| t[0] >= r[0] && t[1] >= r[1] && t[2] <= r[2] && t[3] <= r[3])
        };
        drawings
            .into_iter()
            .enumerate()
            .filter_map(|(i, user)| {
                let r = map?.rect(user);
                Some((
                    i,
                    [r[0] - AROUND, r[1] - AROUND, r[2] + AROUND, r[3] + AROUND],
                ))
            })
            .filter(|(_, r)| pictures::contains(*r, (px, py)))
            .filter(|(_, r)| !pictures::is_background(*r, size))
            .filter(|(_, r)| !holds_text(*r))
            .min_by(|a, b| area(a.1).total_cmp(&area(b.1)))
            .map(|(i, rect)| Drawing {
                page: index,
                index: i,
                rect,
            })
    }

    /// Unselects the picture, the drawn shape or the text selected across paragraphs, if one is
    /// selected. Gives whether one was.
    fn clear_picture(&self) -> bool {
        self.typed_at.take();
        let drawing = self.drawing.take().is_some();
        let span = self.span.take().map(|s| s.page_range());
        if let Some((first, last)) = span {
            self.span_wanted.set(None);
            for page in first..=last {
                self.redraw_page_marks(page);
            }
        }
        if self.picture.take().is_none() && !drawing && span.is_none() {
            return false;
        }
        if self.edit.borrow().is_none() {
            self.im.focus_out();
            self.im.reset();
            self.remove_cursor_layer();
        }
        true
    }

    /// The pictures on page `index`, bottom first, each with its box on the page as shown and
    /// in user space: the ones that were in the file, then the added ones (drawn over them).
    /// Artwork groups are offered only when they hold a picture.
    fn picture_candidates(&self, index: usize) -> Vec<(Pick, [f64; 4])> {
        let started = Instant::now();
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return Vec::new();
        };
        let objects = match d.editable_objects(index) {
            Ok(objects) => objects,
            Err(e) => {
                eprintln!(
                    "redsnout-editor: the pictures of page {} are not read: {e}",
                    index + 1
                );
                return Vec::new();
            }
        };
        let map = ViewMap::of(d, index);
        let rect_of = |user: [f64; 4]| map.map(|m| m.rect(user));
        // Artwork groups (Form objects) count only when they hold a picture: logos and
        // drawings are left alone. This reads the whole page, so it is timed.
        let holding: std::collections::HashSet<usize> = if objects.iter().any(|o| {
            o.target.kind == pdfcraft_engine::ObjectKind::Image && o.content_type == "form"
        }) {
            d.page_pictures_job(index)
                .map(|job| job().into_iter().map(|(i, _)| i).collect())
                .unwrap_or_default()
        } else {
            Default::default()
        };
        let mut existing = Vec::new();
        let mut added = Vec::new();
        for o in objects.iter().filter(|o| match o.target.kind {
            pdfcraft_engine::ObjectKind::Image => {
                o.content_type == "image" || holding.contains(&o.target.index)
            }
            pdfcraft_engine::ObjectKind::Added => o.content_type == "image",
            pdfcraft_engine::ObjectKind::Text => false,
        }) {
            let (which, list) = match o.target.kind {
                pdfcraft_engine::ObjectKind::Image => {
                    (Which::Existing(o.target.index), &mut existing)
                }
                pdfcraft_engine::ObjectKind::Added => (Which::Added(o.target.index), &mut added),
                pdfcraft_engine::ObjectKind::Text => continue,
            };
            if let Some(view) = rect_of(o.rect) {
                list.push(((which, o.rect), view));
            }
        }
        eprintln!(
            "redsnout-editor: found {} pictures on page {} in {} ms",
            existing.len() + added.len(),
            index + 1,
            started.elapsed().as_millis()
        );
        existing.extend(added);
        existing
    }

    /// A click on page `index` at (px, py) points that is on no paragraph: selects the picture
    /// there, or unselects. A picture over most of the page (a background, or the scan of a
    /// scanned page) is never selected by a click, single or double: a double click on a
    /// scanned page selected the scan, and Delete then took the whole page away. A picture added
    /// in Redsnout Editor is no background, however big. A shape the page draws is never selected (a click
    /// on a book whose letters are drawn shapes picked one, and Delete took it away): that is for
    /// Select Objects.
    fn pick_picture(&self, index: usize, px: f64, py: f64) {
        let candidates = self.picture_candidates(index);
        let size = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index).map(|p| (p.width_pt, p.height_pt)));
        let background = |(which, _): &(Which, [f64; 4]), rect: [f64; 4]| {
            matches!(which, Which::Existing(_))
                && size.is_some_and(|size| pictures::is_background(rect, size))
        };
        let list: Vec<_> = candidates
            .iter()
            .filter(|(id, rect)| !background(id, *rect))
            .map(|(id, rect)| (*id, *rect))
            .collect();
        let hit = pictures::pick(&list, (px, py));
        let on_background = candidates
            .iter()
            .any(|(id, rect)| background(id, *rect) && pictures::contains(*rect, (px, py)));
        match hit {
            Some(((which, user), rect)) => self.select_picture(Selected {
                page: index,
                which,
                rect,
                user,
                drag: None,
            }),
            None => {
                self.tell_outlined(index, px, py);
                if self.clear_picture() {
                    self.changed();
                }
                if on_background {
                    self.tell_scan(index);
                }
            }
        }
    }

    /// A click on a drawn shape the size of a letter on a page without any text: says once per
    /// document that the page's text is drawn as shapes. Such a page (a book whose text was
    /// turned into outlines) looks like text, but the letters typed there go nowhere.
    fn tell_outlined(&self, index: usize, px: f64, py: f64) {
        /// The largest a letter's outline is taken to be, in points (with the margin a
        /// shape is picked within).
        const LETTER: f64 = 48.0;
        let without_text = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let Some(d) = doc.session.get(doc.id) else {
                return;
            };
            !doc.uneditable_told.get() && d.text_blocks(index).is_empty()
        };
        let letter = |r: [f64; 4]| r[2] - r[0] <= LETTER && r[3] - r[1] <= LETTER;
        if !without_text
            || !self
                .drawing_at(index, px, py)
                .is_some_and(|d| letter(d.rect))
        {
            return;
        }
        if let Some(doc) = self.doc.borrow().as_ref() {
            doc.uneditable_told.set(true);
        }
        self.notify("The text on this page is drawn as shapes, so it can't be edited as text.");
    }

    /// A click on the page-sized picture of a page without any text: says once per document
    /// that the page is a scan, whose text is part of the picture.
    fn tell_scan(&self, index: usize) {
        let first = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            let Some(d) = doc.session.get(doc.id) else {
                return;
            };
            !doc.scan_told.get() && d.text_blocks(index).is_empty()
        };
        if first {
            if let Some(doc) = self.doc.borrow().as_ref() {
                doc.scan_told.set(true);
            }
            self.notify("This page is a scan. Its text cannot be edited.");
        }
    }

    /// A click at (px, py) points on page `index` that is on an added picture selects it. Gives
    /// whether it was. Pages without added items are not searched.
    fn pick_added_picture(&self, index: usize, px: f64, py: f64) -> bool {
        let picked = self.added_picture_at(index, px, py);
        let hit = picked.is_some();
        if let Some(picture) = picked {
            self.select_picture(picture);
        }
        hit
    }

    /// The added picture a click at (px, py) points on page `index` picks, if one is there.
    fn added_picture_at(&self, index: usize, px: f64, py: f64) -> Option<Selected> {
        let any = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.session.get(d.id))
            .is_some_and(|d| d.added().iter().any(|a| a.page == index));
        if !any {
            return None;
        }
        let list: Vec<_> = self
            .picture_candidates(index)
            .into_iter()
            .filter(|((which, _), _)| matches!(which, Which::Added(_)))
            .collect();
        pictures::pick(&list, (px, py)).map(|((which, user), rect)| Selected {
            page: index,
            which,
            rect,
            user,
            drag: None,
        })
    }

    /// A press at (px, py) points on page `index`: when it is on the selected picture, a drag
    /// that moves it (or resizes it, from a corner) begins. Gives whether it did.
    /// Whether a finger on the touch screen at (x, y) on page `index` (in the page's pixels)
    /// moves the page when it is dragged, or is a tap when it lifts without moving. It does
    /// unless it is on the selected picture (a drag moves or resizes that) or a tool that
    /// draws with a drag is on (object selection, adding a text box): those take the finger
    /// at once, as they take the mouse.
    fn touch_moves_page(&self, index: usize, x: f64, y: f64) -> bool {
        if self.object_mode() || self.add_text_mode.get() || self.shape_tool.get().is_some() {
            return false;
        }
        let (Some((_, px, py)), Some(per_point)) =
            (self.page_point(index, x, y), self.per_point(index))
        else {
            return true;
        };
        !self
            .picture
            .borrow()
            .as_ref()
            .filter(|s| s.page == index)
            .is_some_and(|s| {
                pictures::handle_at(s.rect, (px, py), (HANDLE + 2.0) / per_point).is_some()
                    || pictures::contains(s.rect, (px, py))
            })
    }

    fn press_picture(&self, index: usize, px: f64, py: f64) -> bool {
        let Some(per_point) = self.per_point(index) else {
            return false;
        };
        let mut selected = self.picture.borrow_mut();
        let Some(s) = selected.as_mut().filter(|s| s.page == index) else {
            return false;
        };
        let corner = pictures::handle_at(s.rect, (px, py), (HANDLE + 2.0) / per_point);
        if corner.is_none() && !pictures::contains(s.rect, (px, py)) {
            return false;
        }
        s.drag = Some(Drag {
            corner,
            start: (px, py),
            from: s.rect,
            now: s.rect,
            over: Some((index, s.rect)),
        });
        drop(selected);
        self.cursor_layer.grab_focus();
        true
    }

    /// The pointer is at (px, py) points during a drag of the selected picture on page
    /// `index` (`pointer`: the same place in the scrolling area's pixels): its new box
    /// follows, also onto another page. Gives whether a picture drag is going.
    fn drag_picture(&self, index: usize, px: f64, py: f64, pointer: Option<(f64, f64)>) -> bool {
        let mut selected = self.picture.borrow_mut();
        let Some(s) = selected.as_mut().filter(|s| s.page == index) else {
            return false;
        };
        let Some(drag) = s.drag.as_mut() else {
            return false;
        };
        if let Some(corner) = drag.corner {
            drag.now = pictures::resize(drag.from, corner, (px, py));
            drop(selected);
            self.redraw_cursor_layer();
            return true;
        }
        drop(selected);
        match pointer {
            Some(p) => {
                self.drag_pointer.set(Some(p));
                self.follow_pointer();
                self.start_drag_scroll();
            }
            None => {
                // Not placed on screen: as before, the picture stays on its page.
                let mut selected = self.picture.borrow_mut();
                if let Some(d) = selected.as_mut().and_then(|s| s.drag.as_mut()) {
                    d.now = pictures::translate(d.from, px - d.start.0, py - d.start.1);
                    d.over = Some((index, d.now));
                }
            }
        }
        self.redraw_cursor_layer();
        true
    }

    /// Where the moved picture would land with the pointer where it is: on the page under it
    /// (the page the picture is from also counts a little outside its edge, so a drag that
    /// overshoots it keeps the picture at the edge), or nowhere.
    fn follow_pointer(&self) {
        let Some(pointer) = self.drag_pointer.get() else {
            return;
        };
        let Some((from, start, rect)) = self
            .picture
            .borrow()
            .as_ref()
            .and_then(|s| s.drag.as_ref().map(|d| (s.page, d.start, d.from)))
        else {
            return;
        };
        let area = (
            f64::from(self.scroller.width()),
            f64::from(self.scroller.height() - self.bottom_inset.get()),
        );
        let boxes: Vec<(usize, [f64; 4], f64)> = {
            let guard = self.doc.borrow();
            let Some(doc) = guard.as_ref() else { return };
            doc.pages
                .iter()
                .enumerate()
                .filter(|(_, p)| p.overlay.is_mapped())
                .filter_map(|(i, p)| {
                    let b = p.overlay.compute_bounds(&self.scroller)?;
                    let (x, y) = (f64::from(b.x()), f64::from(b.y()));
                    let (w, h) = (f64::from(b.width()), f64::from(b.height()));
                    (w > 0.0).then_some((i, [x, y, x + w, y + h], w / p.width_pt))
                })
                .collect()
        };
        let inside =
            pointer.0 >= 0.0 && pointer.1 >= 0.0 && pointer.0 < area.0 && pointer.1 < area.1;
        let rects: Vec<_> = boxes.iter().map(|(i, r, _)| (*i, *r)).collect();
        let slack = |r: [f64; 4]| [r[0] - 24.0, r[1] - 24.0, r[2] + 24.0, r[3] + 24.0];
        let target = if !inside {
            None
        } else {
            pictures::page_under(&rects, pointer).or_else(|| {
                let near: Vec<_> = rects
                    .iter()
                    .filter(|(i, _)| *i == from)
                    .map(|(i, r)| (*i, slack(*r)))
                    .collect();
                pictures::page_under(&near, pointer)
            })
        };
        let over = target.and_then(|page| {
            let (_, b, per_point) = boxes.iter().find(|(i, _, _)| *i == page)?;
            let (lx, ly) = (
                (pointer.0 - b[0]) / per_point,
                (pointer.1 - b[1]) / per_point,
            );
            if page == from {
                let r = pictures::translate(rect, lx - start.0, ly - start.1);
                return Some((page, r));
            }
            let size = self
                .doc
                .borrow()
                .as_ref()
                .and_then(|d| d.pages.get(page).map(|p| (p.width_pt, p.height_pt)))?;
            let (gx, gy) = (start.0 - rect[0], start.1 - rect[1]);
            let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
            let r = [lx - gx, ly - gy, lx - gx + w, ly - gy + h];
            Some((page, pictures::fit_on_page(r, size)))
        });
        let old = {
            let mut selected = self.picture.borrow_mut();
            let Some(d) = selected.as_mut().and_then(|s| s.drag.as_mut()) else {
                return;
            };
            let old = d.over.map(|(p, _)| p);
            d.over = over;
            d.now = match over {
                Some((p, r)) if p == from => r,
                _ => d.from,
            };
            old
        };
        for page in [old, over.map(|(p, _)| p)].into_iter().flatten() {
            if page != from {
                self.redraw_page_marks(page);
            }
        }
        self.redraw_cursor_layer();
    }

    /// The page under the pointer (in the scrolling area's own pixels), or else the page on
    /// screen nearest to it, and the pointer's place on that page in points.
    fn page_under_pointer(&self, pointer: Option<(f64, f64)>) -> Option<(usize, f64, f64)> {
        let (x, y) = pointer?;
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        doc.pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.overlay.is_mapped())
            .filter_map(|(i, p)| {
                let b = p.overlay.compute_bounds(&self.scroller)?;
                let (left, top) = (f64::from(b.x()), f64::from(b.y()));
                let (w, h) = (f64::from(b.width()), f64::from(b.height()));
                if w <= 0.0 {
                    return None;
                }
                let dx = (left - x).max(x - (left + w)).max(0.0);
                let dy = (top - y).max(y - (top + h)).max(0.0);
                let per_point = w / p.width_pt;
                Some((
                    dx.hypot(dy),
                    (i, (x - left) / per_point, (y - top) / per_point),
                ))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, found)| found)
    }

    /// Scrolls the scrolling view while a moved picture, or the end of a selection, is held
    /// near its top or bottom edge, so pages further away can be reached.
    fn start_drag_scroll(&self) {
        if self.drag_scroll.borrow().is_some() || self.mode.get() != ViewMode::Scroll {
            return;
        }
        let me = self.me.clone();
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(view) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let going = view.span_drag.get()
                || view
                    .picture
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.drag.as_ref().is_some_and(|d| d.corner.is_none()));
            if !going {
                view.drag_scroll.take();
                return glib::ControlFlow::Break;
            }
            if let Some((_, y)) = view.drag_pointer.get() {
                let height = f64::from(view.scroller.height() - view.bottom_inset.get());
                let step = pictures::autoscroll(y, height);
                if step != 0.0 {
                    let adj = view.scroller.vadjustment();
                    let to =
                        (adj.value() + step).clamp(0.0, (adj.upper() - adj.page_size()).max(0.0));
                    if (to - adj.value()).abs() > 0.01 {
                        adj.set_value(to);
                        view.follow_pointer();
                        // The selection's end stays under the pointer.
                        if view.span_drag.get()
                            && let Some((page, x, y)) =
                                view.page_under_pointer(view.drag_pointer.get())
                        {
                            view.span_point(page, x, y);
                        }
                    }
                }
            }
            glib::ControlFlow::Continue
        });
        self.drag_scroll.replace(Some(id));
    }

    /// Draws the rubber-band preview rectangle while dragging out a new text box.
    fn draw_text_box_drag(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let Some((page, x0, y0, x1, y1)) = self.text_box_drag.get() else {
            return;
        };
        if page != index {
            return;
        }
        let per_point = f64::from(area.width()) / width_pt;
        let left = x0.min(x1) * per_point;
        let top = y0.min(y1) * per_point;
        let w = ((x1 - x0).abs().max(24.0)) * per_point;
        let h = ((y1 - y0).abs().max(24.0)) * per_point;
        let accent = crate::ACCENT;
        cr.set_source_rgba(
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
            0.12,
        );
        cr.rectangle(left, top, w, h);
        let _ = cr.fill();
        cr.set_source_rgb(
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
        );
        cr.set_line_width(1.5);
        cr.set_dash(&[4.0, 3.0], 0.0);
        cr.rectangle(left, top, w, h);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }

    /// Opens the right-click context menu on page `index` at `(x, y)` pixels.
    fn open_context_menu(&self, index: usize, x: f64, y: f64) {
        let Some((_, px, py)) = self.page_point(index, x, y) else {
            return;
        };
        let Some(sizer) = self
            .doc
            .borrow()
            .as_ref()
            .and_then(|d| d.pages.get(index).map(|p| p.sizer.clone()))
        else {
            return;
        };
        if let Some(old) = self.context_menu.take() {
            old.popdown();
            old.unparent();
        }
        if self.object_mode() {
            self.select_under(index, px, py);
            let menu = crate::objectbar::menu(&self.object_info());
            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.set_has_arrow(false);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.set_parent(&sizer);
            popover.popup();
            self.context_menu.replace(Some(popover.upcast()));
            return;
        }
        let menu_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(4)
            .margin_end(4)
            .build();
        let popover = gtk::Popover::builder()
            .child(&menu_box)
            .has_arrow(false)
            .pointing_to(&gdk::Rectangle::new(x as i32, y as i32, 1, 1))
            .build();
        // Not the overlay itself: it gives its children a place over the page, and a popover
        // that is one of them never shows. This box lies exactly under the page's picture.
        popover.set_parent(&sizer);

        let item = |label: &str, sensitive: bool| {
            let lbl = gtk::Label::builder().label(label).xalign(0.0).build();
            gtk::Button::builder()
                .child(&lbl)
                .css_classes(["flat"])
                .sensitive(sensitive)
                .focus_on_click(false)
                .build()
        };

        // 1. Spell-check suggestions if right-clicked on a misspelled word while editing.
        let misspelled = self.misspelled_at(index, px, py);
        if let Some((word_range, word)) = misspelled {
            let checker = SpellChecker::global();
            let suggestions = checker.suggestions(&word, 5);
            if suggestions.is_empty() {
                let none = item("No spelling suggestions", false);
                menu_box.append(&none);
            } else {
                for sug in suggestions {
                    let btn = item(&sug, true);
                    let me = self.me.clone();
                    let pop = popover.clone();
                    let range = word_range.clone();
                    let replacement = sug.clone();
                    btn.connect_clicked(move |_| {
                        pop.popdown();
                        if let Some(view) = me.upgrade() {
                            view.change_draft(|d, _| {
                                d.replace_range_text(range.clone(), &replacement);
                                true
                            });
                            view.cursor_layer.grab_focus();
                        }
                    });
                    menu_box.append(&btn);
                }
            }
            let add_btn = item("Add to Dictionary", true);
            {
                let me = self.me.clone();
                let pop = popover.clone();
                let w = word.clone();
                add_btn.connect_clicked(move |_| {
                    pop.popdown();
                    SpellChecker::global().add_to_dictionary(&w);
                    if let Some(view) = me.upgrade() {
                        view.cursor_layer.queue_draw();
                        view.cursor_layer.grab_focus();
                    }
                });
            }
            let ign_btn = item("Ignore", true);
            {
                let me = self.me.clone();
                let pop = popover.clone();
                let w = word;
                ign_btn.connect_clicked(move |_| {
                    pop.popdown();
                    SpellChecker::global().ignore(&w);
                    if let Some(view) = me.upgrade() {
                        view.cursor_layer.queue_draw();
                        view.cursor_layer.grab_focus();
                    }
                });
            }
            menu_box.append(&add_btn);
            menu_box.append(&ign_btn);
            menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }

        // 2. Standard clipboard & selection items.
        let has_sel = self
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|e| e.draft.selection().is_some())
            || self.span.borrow().as_ref().is_some_and(|s| !s.is_empty());
        let can_paste = self.edit.borrow().is_some() || self.span.borrow().is_some();

        let cut_btn = item("Cut", has_sel);
        {
            let me = self.me.clone();
            let pop = popover.clone();
            cut_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(view) = me.upgrade() {
                    view.copy(true);
                }
            });
        }
        let copy_btn = item("Copy", has_sel);
        {
            let me = self.me.clone();
            let pop = popover.clone();
            copy_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(view) = me.upgrade() {
                    view.copy(false);
                }
            });
        }
        let paste_btn = item("Paste", can_paste);
        {
            let me = self.me.clone();
            let pop = popover.clone();
            paste_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(view) = me.upgrade() {
                    view.paste(false);
                }
            });
        }
        let select_all_btn = item("Select All", self.has_document());
        {
            let me = self.me.clone();
            let pop = popover.clone();
            select_all_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(view) = me.upgrade() {
                    view.select_all();
                }
            });
        }
        for w in [&cut_btn, &copy_btn, &paste_btn, &select_all_btn] {
            menu_box.append(w);
        }
        menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        // 3. Page insertion & picture items.
        let add_text_btn = item("Add Text Box Here", self.has_document());
        {
            let me = self.me.clone();
            let pop = popover.clone();
            add_text_btn.connect_clicked(move |_| {
                pop.popdown();
                if let Some(view) = me.upgrade()
                    && let Some((pw, ph)) = view
                        .doc
                        .borrow()
                        .as_ref()
                        .and_then(|d| d.pages.get(index).map(|p| (p.width_pt, p.height_pt)))
                {
                    let right = (pw - 72.0).max(px + 180.0).min(pw - 18.0);
                    let rect = [px, py, right, (py + 36.0).min(ph - 18.0)];
                    let (family, size) = (FontFamily::Helvetica, 12.0);
                    view.start_new_text_box(index, rect, family, size, BoxKind::Placed);
                }
            });
        }
        menu_box.append(&add_text_btn);

        let add_pic_btn = item("Add Picture Here…", self.has_document());
        add_pic_btn.set_action_name(Some("win.add-picture"));
        {
            let pop = popover.clone();
            add_pic_btn.connect_clicked(move |_| pop.popdown());
        }
        menu_box.append(&add_pic_btn);

        if self.picture_selected() {
            let rem_pic_btn = item("Remove Picture", true);
            {
                let me = self.me.clone();
                let pop = popover.clone();
                rem_pic_btn.connect_clicked(move |_| {
                    pop.popdown();
                    if let Some(view) = me.upgrade() {
                        view.remove_picture();
                    }
                });
            }
            menu_box.append(&rem_pic_btn);
        }

        let me = self.me.clone();
        popover.connect_closed(move |p| {
            if let Some(view) = me.upgrade() {
                let mut slot = view.context_menu.borrow_mut();
                if slot.as_ref() == Some(p)
                    && let Some(old) = slot.take()
                {
                    old.unparent();
                }
            }
        });
        popover.popup();
        self.context_menu.replace(Some(popover));
    }

    /// Returns `(byte_range, word)` if `(px, py)` on `page` lands on a misspelled word in the
    /// currently edited paragraph.
    fn misspelled_at(&self, page: usize, px: f64, py: f64) -> Option<(Range<usize>, String)> {
        let edit = self.edit.borrow();
        let e = edit.as_ref()?;
        if e.page != page {
            return None;
        }
        let checker = SpellChecker::global();
        if !checker.is_loaded() || !self.page_reads_english(page) {
            return None;
        }
        let at = e
            .placement
            .as_ref()
            .and_then(|p| p.offset_near(&e.draft, px, py))
            .unwrap_or(e.draft.cursor);
        for span in checker.misspelled_spans(&e.draft.text) {
            if span.range.start <= at && at <= span.range.end {
                return Some((span.range, span.word));
            }
        }
        None
    }

    /// Lists `(page, block_index, text)` of all editable paragraphs in the document starting from
    /// the current page (used by the Spell Check dialog).
    pub fn spellcheck_blocks(&self) -> Vec<(usize, usize, String)> {
        self.flush_draft();
        let guard = self.doc.borrow();
        let Some(doc) = guard.as_ref() else {
            return Vec::new();
        };
        let Some(d) = doc.session.get(doc.id) else {
            return Vec::new();
        };
        let count = doc.pages.len();
        if count == 0 {
            return Vec::new();
        }
        let start = self.current_page().min(count - 1);
        let mut out = Vec::new();
        for k in 0..count {
            let page = (start + k) % count;
            let lines = d.text_lines(page);
            let blocks = d.text_blocks(page);
            if !reads_english(doc, page, &blocks) {
                continue;
            }
            for (i, b) in blocks.iter().enumerate() {
                let (text, _, _) = block_draft(b, &lines);
                if !text.trim().is_empty() {
                    out.push((page, i, text));
                }
            }
        }
        out
    }

    /// Whether page `page`'s text reads as English, the only language the spelling dictionary
    /// knows: on a page in another language nearly every word would be marked as misspelled.
    /// A page with too little text to tell counts as English.
    fn page_reads_english(&self, page: usize) -> bool {
        let guard = self.doc.borrow();
        let Some(doc) = guard.as_ref() else {
            return true;
        };
        if let Some(&english) = doc.english.borrow().get(&page) {
            return english;
        }
        let Some(d) = doc.session.get(doc.id) else {
            return true;
        };
        reads_english(doc, page, &d.text_blocks(page))
    }

    /// Replaces `range` in paragraph `(page, block)` with `replacement` (one undo step) and
    /// brings the page into view. Used by the Spell Check dialog.
    pub fn replace_spellcheck_word(
        &self,
        page: usize,
        block: usize,
        range: Range<usize>,
        replacement: &str,
    ) -> bool {
        self.stop_editing();
        let updated = {
            let guard = self.doc.borrow();
            let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
                return false;
            };
            let lines = d.text_lines(page);
            let blocks = d.text_blocks(page);
            let Some(b) = blocks.get(block) else {
                return false;
            };
            let (text, formats, _) = block_draft(b, &lines);
            let mut draft = Draft::new(text, formats);
            draft.replace_range_text(range, replacement);
            (draft.text.clone(), draft.ranges())
        };
        let edit = Edit::EditTextBlock {
            page,
            block,
            text: updated.0,
            style: block_style(&updated.1, ParagraphFormat::default(), None),
        };
        let ok = self.apply_picture_edit(page, edit);
        if ok {
            self.go_to_page(page);
        }
        ok
    }

    /// The button was let go: the picture takes the box it was dragged to, on its page or on
    /// the page it was dropped on. One undo step.
    fn finish_picture_drag(&self, index: usize) {
        if self.finish_shape_drag() || self.finish_object_drag() {
            return;
        }
        if let Some((page, x0, y0, x1, y1)) = self.text_box_drag.take() {
            self.redraw_page_marks(page);
            // The borrow of the document ends here: starting the box may hand a draft to the
            // engine, which borrows the document again.
            let size = self
                .doc
                .borrow()
                .as_ref()
                .and_then(|d| d.pages.get(page).map(|p| (p.width_pt, p.height_pt)));
            if let Some((pw, ph)) = size {
                let dragged_w = (x1 - x0).abs();
                let rect = if dragged_w >= 24.0 {
                    [
                        x0.min(x1),
                        y0.min(y1),
                        x0.max(x1),
                        y0.max(y1).max(y0.min(y1) + 28.0),
                    ]
                } else {
                    // Single click in Add Text Box mode: default width from click x to right margin.
                    let right = (pw - 72.0).max(x0 + 180.0).min(pw - 18.0);
                    [x0, y0, right, (y0 + 36.0).min(ph - 18.0)]
                };
                let (family, size) = (FontFamily::Helvetica, 12.0);
                self.start_new_text_box(page, rect, family, size, BoxKind::Placed);
            }
            return;
        }
        if let Some(id) = self.drag_scroll.take() {
            id.remove();
        }
        self.drag_pointer.set(None);
        self.span_drag.set(false);
        let drag = {
            let mut selected = self.picture.borrow_mut();
            let Some(s) = selected.as_mut().filter(|s| s.page == index) else {
                return;
            };
            s.drag.take()
        };
        let Some(d) = drag else {
            self.redraw_cursor_layer();
            return;
        };
        if let Some((page, _)) = d.over
            && page != index
        {
            self.redraw_page_marks(page);
        }
        self.redraw_cursor_layer();
        match d.over {
            // Dropped on another page.
            Some((page, rect)) if d.corner.is_none() && page != index => {
                self.move_picture_to(index, page, rect);
            }
            // Dropped on no page: it stays where it was.
            None if d.corner.is_none() => {}
            _ => {
                if d.now.iter().zip(d.from).any(|(a, b)| (a - b).abs() > 0.5) {
                    self.commit_picture(index, d.now);
                }
            }
        }
    }

    /// Moves or resizes the selected picture to `new` (a box on the page as shown).
    fn commit_picture(&self, page: usize, new: [f64; 4]) {
        let Some((which, old_user)) = self.picture.borrow().as_ref().map(|s| (s.which, s.user))
        else {
            return;
        };
        // With the text making room for it, in one step. Where the text can't: the picture goes
        // there all the same, in front of the text, which goes back to where it was.
        let mut in_front = None;
        let built = {
            let guard = self.doc.borrow();
            let Some((doc, d)) = guard
                .as_ref()
                .and_then(|doc| doc.session.get(doc.id).map(|d| (doc, d)))
            else {
                return;
            };
            let height = doc.pages.get(page).map_or(0.0, |p| p.height_pt);
            match which {
                Which::Added(index) => {
                    d.added()
                        .iter()
                        .filter(|a| a.page == page)
                        .nth(index)
                        .map(|a| {
                            let update = Edit::UpdateContent {
                                page,
                                index,
                                content: a.content.with_rect(view_to_display(new, height)),
                            };
                            let edit = match self.wrapped_around(page, index) {
                                Some(w) => {
                                    in_front =
                                        self.wrapped_as(page, index, PictureWrap::Front).ok().map(
                                            |front| (front.edit(page, Some(update.clone())), front),
                                        );
                                    w.edit(page, Some(update))
                                }
                                None => update,
                            };
                            (edit, new)
                        })
                }
                Which::Existing(index) => {
                    let a = d.measurement_to_user(page, [new[0], new[1]]);
                    let b = d.measurement_to_user(page, [new[2], new[3]]);
                    match (a, b) {
                        (Ok(a), Ok(b)) => {
                            let user = pictures::normalized([a[0], a[1], b[0], b[1]]);
                            Some((
                                Edit::EditPageImage {
                                    page,
                                    index,
                                    change: pdfcraft_engine::ImageEdit::Transform(
                                        pictures::rect_to_rect(old_user, user),
                                    ),
                                },
                                user,
                            ))
                        }
                        _ => None,
                    }
                }
            }
        };
        let Some((edit, user)) = built else {
            self.report("the picture is no longer there");
            self.clear_picture();
            self.changed();
            return;
        };
        let wraps = in_front.is_some();
        let done = match in_front {
            None => self.apply_picture_edit(page, edit),
            Some((plain, front)) => match self.try_pictures_edit(&[page], edit) {
                Ok(()) => true,
                Err(why) => {
                    let done = self.apply_picture_edit(page, plain);
                    if done {
                        self.set_reflow(page, front);
                        self.report(&format!("the picture is in front of the text: {why}"));
                    }
                    done
                }
            },
        };
        if done {
            if let Some(s) = self.picture.borrow_mut().as_mut() {
                s.rect = new;
                s.user = user;
            }
            if wraps {
                self.flow_after_picture(page);
                self.changed();
            }
        }
        // Also when the edit was refused: the frame goes back to where the picture is.
        self.redraw_cursor_layer();
    }

    /// The pointer's name over the selected picture of page `index` at (px, py) points: a
    /// resize arrow on a corner, the move cross on the picture.
    fn picture_cursor(&self, index: usize, px: f64, py: f64) -> Option<&'static str> {
        let per_point = self.per_point(index)?;
        let selected = self.picture.borrow();
        let s = selected.as_ref().filter(|s| s.page == index)?;
        match pictures::handle_at(s.rect, (px, py), (HANDLE + 2.0) / per_point) {
            Some(corner) => Some(corner.cursor()),
            None => pictures::contains(s.rect, (px, py)).then_some("move"),
        }
    }

    /// While a picture is dragged over page `index` that is not its own: where it would land.
    fn draw_drop_preview(
        &self,
        index: usize,
        width_pt: f64,
        area: &gtk::DrawingArea,
        cr: &gtk::cairo::Context,
    ) {
        let selected = self.picture.borrow();
        let Some((page, rect)) = selected
            .as_ref()
            .filter(|s| s.page != index)
            .and_then(|s| s.drag.as_ref())
            .and_then(|d| d.over)
        else {
            return;
        };
        if page != index {
            return;
        }
        let per_point = f64::from(area.width()) / width_pt;
        let [x0, y0, x1, y1] = rect.map(|v| v * per_point);
        let accent = crate::ACCENT;
        let (r, g, b) = (
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
        );
        cr.set_source_rgba(r, g, b, 0.25);
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        let _ = cr.fill();
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(2.0);
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        let _ = cr.stroke();
    }

    /// Draws the selected picture's frame in the accent colour with a handle on each corner
    /// (and, while it is dragged, where it would land).
    fn draw_picture_frame(&self, area: &gtk::DrawingArea, cr: &gtk::cairo::Context) {
        // The layer may be only the frame's box (see `fit_cursor_layer`), so the page's scale
        // is taken from the page and not from the layer's width.
        let scale_of = |page: usize| {
            let guard = self.doc.borrow();
            let p = guard.as_ref()?.pages.get(page)?;
            let per_point = if area.margin_start() == 0 && area.width_request() < 0 {
                f64::from(area.width()) / p.width_pt
            } else {
                p.height / p.height_pt
            };
            (per_point > 0.0).then_some(per_point)
        };
        if let Some(d) = self.drawing.borrow().as_ref()
            && let Some(per_point) = scale_of(d.page)
        {
            let [x0, y0, x1, y1] = d.rect.map(|v| v * per_point);
            let accent = crate::ACCENT;
            cr.set_source_rgb(
                f64::from(accent.red()),
                f64::from(accent.green()),
                f64::from(accent.blue()),
            );
            cr.set_line_width(2.0);
            cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            let _ = cr.stroke();
        }
        let selected = self.picture.borrow();
        let Some(s) = selected.as_ref() else { return };
        let Some(per_point) = scale_of(s.page) else {
            return;
        };
        let [x0, y0, x1, y1] = s
            .drag
            .as_ref()
            .map_or(s.rect, |d| d.now)
            .map(|v| v * per_point);
        let accent = crate::ACCENT;
        let (r, g, b) = (
            f64::from(accent.red()),
            f64::from(accent.green()),
            f64::from(accent.blue()),
        );
        if s.drag.is_some() {
            cr.set_source_rgba(r, g, b, 0.15);
            cr.rectangle(x0, y0, x1 - x0, y1 - y0);
            let _ = cr.fill();
        }
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(2.0);
        cr.rectangle(x0, y0, x1 - x0, y1 - y0);
        let _ = cr.stroke();
        for corner in Corner::ALL {
            let (cx, cy) = pictures::corner_point([x0, y0, x1, y1], corner);
            cr.rectangle(cx - HANDLE / 2.0, cy - HANDLE / 2.0, HANDLE, HANDLE);
            cr.set_source_rgb(1.0, 1.0, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }
    }
}

/// The part of a page `width` by `height` pixels that the frame of a picture or shape with the
/// box `rect` (in points, `per_point` pixels each) is drawn on: the frame, the handles on its
/// corners and a little around them, kept inside the page. Left, top, width and height.
fn frame_area(rect: [f64; 4], per_point: f64, width: f64, height: f64) -> [i32; 4] {
    let around = HANDLE + 8.0;
    // One pixel at least stays between the low edge and the page's far edge.
    let low = |a: f64, b: f64, most: f64| {
        (a.min(b) * per_point - around)
            .floor()
            .clamp(0.0, (most - 1.0).max(0.0))
    };
    let high = |a: f64, b: f64, least: f64, most: f64| {
        (a.max(b) * per_point + around)
            .ceil()
            .clamp(least, most.max(least))
    };
    let (left, top) = (low(rect[0], rect[2], width), low(rect[1], rect[3], height));
    let right = high(rect[0], rect[2], left, width);
    let bottom = high(rect[1], rect[3], top, height);
    [
        left as i32,
        top as i32,
        (right - left).max(1.0) as i32,
        (bottom - top).max(1.0) as i32,
    ]
}

/// The typed paragraph could not keep out from under a picture the text makes room for (`e`,
/// when it was tried): said in the log, the text is typed all the same.
/// Opens `bytes`, the document at `path`, in an engine session of its own, with `password` if
/// it has one. Slow on a large file, and needs nothing from the window: done on another thread,
/// then the session is handed to [`PageView::adopt`].
pub fn open_session(
    path: &str,
    bytes: Arc<Vec<u8>>,
    password: Option<&str>,
) -> Result<(Session, DocId), pdfcraft_render::OpenError> {
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut session = Session::new();
    let started = Instant::now();
    let id = session.open(&name, Some(path.to_owned()), bytes, password)?;
    if let Some(doc) = session.get(id) {
        eprintln!(
            "redsnout-editor: opened {name}: {} pages in {} ms",
            doc.info.pages.len(),
            started.elapsed().as_millis()
        );
    }
    Ok((session, id))
}

/// Whether `blocks`, the paragraphs of page `page`, read as English (see
/// [`SpellChecker::is_english`]); a verdict is kept for the page, too little text is English
/// and asked again (a new page being typed on).
fn reads_english(doc: &OpenDoc, page: usize, blocks: &[pdfcraft_engine::TextBlock]) -> bool {
    if let Some(&english) = doc.english.borrow().get(&page) {
        return english;
    }
    let text = blocks
        .iter()
        .map(|b| b.reflow_text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    match SpellChecker::global().is_english(&text) {
        Some(english) => {
            doc.english.borrow_mut().insert(page, english);
            english
        }
        None => true,
    }
}

/// A paragraph's text as it is typed into, how each of its characters looks, and the family of
/// its font.
fn block_draft(
    b: &pdfcraft_engine::TextBlock,
    lines: &[pdfcraft_engine::TextLine],
) -> (String, Vec<Format>, String) {
    let runs: Vec<_> = b
        .spans
        .iter()
        .filter_map(|(range, line)| {
            let l = lines.get(*line)?;
            let look = Format {
                bold: l.bold,
                italic: l.italic,
                underline: l.underline,
                strikethrough: l.strikethrough,
                script: l.script,
                render_mode: l.render_mode,
                color: l.color,
                size: l.size,
                ..Format::default()
            };
            Some((range.clone(), look))
        })
        .collect();
    // Ligature characters become their letters, so the draft is what the page's text layer
    // lists.
    let mut text = expand_ligatures(&b.reflow_text);
    // An item with no text yet has the space its text comes after: the page may not say so, when
    // its arrow is drawn lower than the text and the space stands on the text's row.
    if text == "➡" {
        text.push(' ');
    }
    let formats = formats_from_runs(&text, &b.editor_text, &runs);
    let family = b
        .spans
        .first()
        .and_then(|(_, line)| lines.get(*line))
        .map_or_else(String::new, |l| font_family(&l.base_font));
    (text, formats, family)
}

/// Applies the first of `tries` the engine accepts (in place of the last edit, with `replace`),
/// and gives the error of the last one when it accepts none.
fn try_in_turn(
    doc: &mut OpenDoc,
    tries: Vec<Edit>,
    replace: bool,
) -> Result<(), pdfcraft_engine::EditError> {
    let mut last = None;
    for edit in tries {
        if let Some(e) = last.take() {
            eprintln!("redsnout-editor: the typed text could not make room for the picture: {e}");
        }
        let result = if replace {
            doc.replace_last(edit)
        } else {
            doc.apply(edit, None)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| pdfcraft_engine::EditError::Invalid("nothing to apply".into())))
}

/// How a page's user space maps to the page as shown (points, y down), asked of the engine once
/// for all the boxes of the page. Each `measurement_to_view` finds the page by walking the page
/// tree from the first page, which in a large book can take tens of milliseconds; asked twice for
/// each paragraph of a page, a click on page 395 of a 402-page book took 8 seconds. The map is
/// affine, so three points fix it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewMap {
    origin: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl ViewMap {
    /// The map of page `page`, or `None` when the engine can't place points on it.
    pub(crate) fn of(d: &pdfcraft_engine::Document, page: usize) -> Option<Self> {
        let origin = d.measurement_to_view(page, [0.0, 0.0]).ok()?;
        let x = d.measurement_to_view(page, [1.0, 0.0]).ok()?;
        let y = d.measurement_to_view(page, [0.0, 1.0]).ok()?;
        Some(Self {
            origin,
            x: [x[0] - origin[0], x[1] - origin[1]],
            y: [y[0] - origin[0], y[1] - origin[1]],
        })
    }

    /// Point `user` as shown.
    pub(crate) fn point(&self, user: [f64; 2]) -> [f64; 2] {
        [
            self.origin[0] + user[0] * self.x[0] + user[1] * self.y[0],
            self.origin[1] + user[0] * self.x[1] + user[1] * self.y[1],
        ]
    }

    /// Box `user` (two corners) as shown, smallest corner first.
    pub(crate) fn rect(&self, user: [f64; 4]) -> [f64; 4] {
        let a = self.point([user[0], user[1]]);
        let b = self.point([user[2], user[3]]);
        pictures::normalized([a[0], a[1], b[0], b[1]])
    }
}

/// Text selected across paragraphs, kept over an undo or redo (see `PageView::restore_span`).
struct KeptSpan {
    anchor: Place,
    head: Place,
    pages: Vec<usize>,
    all: bool,
    text: String,
}

/// The added pictures of page `index`, `height` points tall: each one's index among the page's
/// added items and its box on the page as shown.
fn added_pictures(
    d: &pdfcraft_engine::Document,
    index: usize,
    height: f64,
) -> Vec<(usize, [f64; 4])> {
    let on_page = d.added().iter().filter(|a| a.page == index);
    on_page
        .enumerate()
        .filter_map(|(i, a)| match &a.content {
            pdfcraft_engine::AddedContent::Image(image) => {
                Some((i, view_to_display(image.rect, height)))
            }
            _ => None,
        })
        .collect()
}

/// The pages of an opened document whose text makes room for their added pictures: every such
/// picture no text is under. The file does not say it, and text typed there later goes on making
/// room.
fn reflow_of(d: &pdfcraft_engine::Document, heights: &[f64]) -> Reflow {
    let mut out = Reflow::new();
    let pages: std::collections::BTreeSet<usize> = d.added().iter().map(|a| a.page).collect();
    for page in pages {
        let pictures = added_pictures(d, page, heights.get(page).copied().unwrap_or(0.0));
        if pictures.is_empty() {
            continue;
        }
        let Some(map) = ViewMap::of(d, page) else {
            continue;
        };
        let text: Vec<[f64; 4]> = d
            .text_lines(page)
            .iter()
            .filter(|l| !l.text.trim().is_empty())
            .map(|l| map.rect(l.rect))
            .collect();
        let under = |r: &[f64; 4]| {
            text.iter().any(|t| {
                t[0] + 1.0 < r[2] && t[2] - 1.0 > r[0] && t[1] + 1.0 < r[3] && t[3] - 1.0 > r[1]
            })
        };
        let beside: std::collections::BTreeSet<usize> = pictures
            .iter()
            .filter(|(_, r)| !under(r))
            .map(|(i, _)| *i)
            .collect();
        if !beside.is_empty() {
            out.insert(
                page,
                Wrapped {
                    base: TextBase::Around(beside.clone()),
                    around: Default::default(),
                    beside,
                },
            );
        }
    }
    out
}

/// A box on the page as shown (y down from the top, `height` points tall) as the engine's
/// display space has it: y up from the bottom.
fn view_to_display(rect: [f64; 4], height: f64) -> [f64; 4] {
    [rect[0], height - rect[3], rect[2], height - rect[1]]
}

/// Whether `label` is just the number of page `index` (counted from 0).
fn is_plain_label(label: &str, index: usize) -> bool {
    !label.starts_with(['0', '+']) && label.parse() == Ok(index + 1)
}

/// Whether the point (x, y) is on a paragraph's box (both in PDF user space), or just next to it.
fn on_box(rect: [f64; 4], x: f64, y: f64) -> bool {
    let [x0, y0, x1, y1] = rect;
    x >= x0.min(x1) - CLICK_SLACK
        && x <= x0.max(x1) + CLICK_SLACK
        && y >= y0.min(y1) - CLICK_SLACK
        && y <= y0.max(y1) + CLICK_SLACK
}

/// The smallest box around all of a match's boxes.
fn hit_bounds(hit: &Hit) -> Option<[f64; 4]> {
    let first = *hit.first()?;
    Some(hit.iter().fold(first, |b, r| {
        [
            b[0].min(r[0]),
            b[1].min(r[1]),
            b[2].max(r[2]),
            b[3].max(r[3]),
        ]
    }))
}

/// The standard font nearest to a paragraph's own, by its name.
fn standard_family(name: &str) -> FontFamily {
    let name = name.to_lowercase();
    if ["courier", "mono", "consol"]
        .iter()
        .any(|n| name.contains(n))
    {
        FontFamily::Courier
    } else if ["times", "serif", "roman", "georgia", "cambria"]
        .iter()
        .any(|n| name.contains(n))
        && !name.contains("sans")
    {
        FontFamily::Times
    } else {
        FontFamily::Helvetica
    }
}

/// How a paragraph is rewritten: in its own formatting except for `ranges`, what `paragraph`
/// sets, and optional `width`, and when it grows, what lies under it on the page moves down to
/// make room (the engine's `push_below`).
/// Whether `line` is an item's marker and nothing else, a bullet (or the arrow in its place) or a number with its point, with
/// or without the space after it: `Some(None)` for a bullet, `Some(Some(n))` for the number `n`.
fn marker_only(line: &str) -> Option<Option<u32>> {
    let line = line.trim();
    if line == "•" || line == "➡" {
        return Some(None);
    }
    let digits = line.strip_suffix('.')?;
    (!digits.is_empty() && digits.len() <= 4 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok().map(Some))
        .flatten()
}

/// How many line ends `text` has after its last letter.
fn end_rows(text: &str) -> usize {
    text[text.trim_end().len()..].matches('\n').count()
}

/// How many line ends `text` starts with.
fn lead_rows(text: &str) -> usize {
    text.len() - text.trim_start_matches('\n').len()
}

fn block_style(
    ranges: &[StyleRange],
    paragraph: ParagraphFormat,
    width: Option<f64>,
) -> pdfcraft_engine::BlockStyle {
    pdfcraft_engine::BlockStyle {
        push_below: true,
        align: paragraph.align,
        line_spacing: paragraph.line_spacing,
        word_spacing: paragraph.word_spacing,
        space_after: paragraph.space_after,
        indent: paragraph.indent,
        rotation: paragraph.rotation,
        blank_hang: paragraph.blank_hang,
        width,
        ranges: ranges
            .iter()
            .map(|r| pdfcraft_engine::RangeStyle {
                range: r.range.clone(),
                family: r.family,
                resource: r.resource.clone(),
                size: r.size,
                color: r.color,
                underline: r.underline,
                strikethrough: r.strikethrough,
                script: r.script,
                render_mode: r.render_mode,
                stroke_color: r.stroke_color,
                stroke_width: r.stroke_width,
                char_spacing: r.char_spacing,
                scale: r.scale,
                bold: r.bold,
                italic: r.italic,
            })
            .collect(),
        ..Default::default()
    }
}

/// Saves the document to `path`: through a temporary file next to it, so a failed write never
/// leaves half a file behind. Updates `doc.path` to `Some(path)` on success.
fn save_to_path(doc: &mut OpenDoc, path: &Path) -> Result<(), String> {
    let bytes = doc.session.save_bytes(doc.id).map_err(|e| e.to_string())?;
    doc.session
        .check_save(doc.id, &bytes)
        .map_err(|e| e.to_string())?;
    crate::props::write_through_temporary(path, bytes.as_slice())?;
    let path_str = path.to_string_lossy().into_owned();
    doc.session
        .mark_saved(doc.id, bytes, Some(path_str))
        .map_err(|e| e.to_string())?;
    doc.path = Some(path.to_path_buf());
    doc.saved_pages = doc.pages.len();
    Ok(())
}

/// Normalizes pasted text: converts `\r\n` and `\r` to `\n`, expands `\t` to 4 spaces, and
/// preserves hard line breaks `\n`.
/// Reads the clipboard's text, all of it, and gives it to `done` (not when there is none). GTK's
/// own text reading ends at a NUL character, and what came after one was lost: the bytes are
/// read whole here, and the NUL is taken out with the other control characters by
/// `normalize_pasted_text`.
fn read_clipboard_text(clipboard: &gdk::Clipboard, done: impl FnOnce(String) + 'static) {
    const TYPES: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];
    let clip = clipboard.clone();
    clipboard.read_async(
        &TYPES,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| {
            let Ok((stream, _)) = result else {
                // None of these types offered: GTK's own reading.
                clip.read_text_async(None::<&gio::Cancellable>, move |text| {
                    if let Ok(Some(text)) = text {
                        done(text.to_string());
                    }
                });
                return;
            };
            let out = gio::MemoryOutputStream::new_resizable();
            let sink = out.clone();
            out.splice_async(
                &stream,
                gio::OutputStreamSpliceFlags::CLOSE_SOURCE
                    | gio::OutputStreamSpliceFlags::CLOSE_TARGET,
                glib::Priority::DEFAULT,
                None::<&gio::Cancellable>,
                move |spliced| {
                    if spliced.is_ok() {
                        let bytes = sink.steal_as_bytes();
                        done(String::from_utf8_lossy(&bytes).into_owned());
                    }
                },
            );
        },
    );
}

pub(crate) fn normalize_pasted_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Builds an HTML fragment for clipboard export with inline formatting (bold, italic, underline,
/// color, font size, family) so pasting into LibreOffice / browsers preserves styles.
pub(crate) fn build_clip_html(text: &str, formats: &[Format]) -> String {
    let mut html = String::from("<!--StartFragment--><div>");
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' {
            html.push_str("<br>");
            i += 1;
            continue;
        }
        let fmt = formats.get(i).cloned().unwrap_or_default();
        let mut j = i + 1;
        while j < chars.len() && chars[j] != '\n' {
            let next_fmt = formats.get(j).cloned().unwrap_or_default();
            if next_fmt != fmt {
                break;
            }
            j += 1;
        }
        let r = (fmt.color[0] * 255.0).round().clamp(0.0, 255.0) as u8;
        let g = (fmt.color[1] * 255.0).round().clamp(0.0, 255.0) as u8;
        let b = (fmt.color[2] * 255.0).round().clamp(0.0, 255.0) as u8;
        let mut style = format!("font-size:{:.1}pt;color:#{r:02x}{g:02x}{b:02x};", fmt.size);
        if fmt.bold {
            style.push_str("font-weight:bold;");
        }
        if fmt.italic {
            style.push_str("font-style:italic;");
        }
        if fmt.underline {
            style.push_str("text-decoration:underline;");
        }
        if let Some(fam) = fmt.family {
            let css_fam = match fam {
                FontFamily::Helvetica => "Helvetica, sans-serif",
                FontFamily::Times => "Times, serif",
                FontFamily::Courier => "Courier, monospace",
            };
            style.push_str(&format!("font-family:{css_fam};"));
        }
        html.push_str(&format!("<span style=\"{style}\">"));
        for &c in &chars[i..j] {
            match c {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                _ => html.push(c),
            }
        }
        html.push_str("</span>");
        i = j;
    }
    html.push_str("</div><!--EndFragment-->");
    html
}

/// Draws a subtle red wavy underline (like MS Word / GNOME Text Editor) between `x0` and `x1`
/// at vertical pixel coordinate `y`.
fn draw_wavy_underline(cr: &gtk::cairo::Context, x0: f64, x1: f64, y: f64) {
    if x1 <= x0 + 1.0 {
        return;
    }
    if cr.save().is_err() {
        return;
    }
    cr.set_source_rgba(0.88, 0.11, 0.14, 0.85);
    cr.set_line_width(1.1);
    let step = 2.5;
    let amp = 1.2;
    let mut x = x0;
    let mut up = true;
    cr.move_to(x, y);
    while x < x1 {
        let next = (x + step).min(x1);
        let dy = if up { -amp } else { amp };
        cr.line_to(next, y + dy);
        x = next;
        up = !up;
    }
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn show_result(picture: &gtk::Picture, result: RenderedPage) {
    if let Some(error) = &result.error {
        eprintln!(
            "redsnout-editor: page {} not drawn: {error}",
            result.request.page + 1
        );
        picture.set_tooltip_text(Some(error));
        return;
    }
    picture.set_paintable(Some(&texture_of(result)));
}

/// Draws `preview` over the edited page's picture `shown` (cairo units: `per_point` pixels per
/// point): the rest of the changed row moved, the typed letters, and the picture's own pixels from
/// just after the row's end where letters were removed or are typed. Moves are whole pixels, so
/// copied letters stay as sharp as the engine drew them.
fn draw_preview(
    cr: &gtk::cairo::Context,
    shown: &Shown,
    p: &Preview,
    family: &str,
    per_point: f64,
    width_pt: f64,
) {
    let Some(surface) = shown.surface() else {
        return;
    };
    let k = per_point;
    // The picture's pixels per point.
    let sp = f64::from(surface.width()) / width_pt;
    let snap = |v: f64| (v * k).round() / k;
    // Copies the picture's part from (x0, y0) to (x1, y1) moved by (dx, dy), cut at x = right.
    let copy = |x0: f64, x1: f64, y0: f64, y1: f64, dx: f64, dy: f64, right: f64| {
        let (dx, dy) = (snap(dx), snap(dy));
        let end = (x1 + dx).min(right);
        if end <= x0 + dx || y1 <= y0 {
            return;
        }
        if cr.save().is_err() {
            return;
        }
        cr.rectangle(
            (x0 + dx) * k,
            (y0 + dy) * k,
            (end - x0 - dx) * k,
            (y1 - y0) * k,
        );
        cr.clip();
        cr.translate(dx * k, dy * k);
        cr.scale(k / sp, k / sp);
        if cr.set_source_surface(surface, 0.0, 0.0).is_ok() {
            if (k / sp - 1.0).abs() < 1e-3 {
                cr.source().set_filter(gtk::cairo::Filter::Nearest);
            }
            let _ = cr.paint();
        }
        let _ = cr.restore();
    };
    let pad = (p.bottom - p.top) * 0.06;
    let (top, bottom) = (p.top - pad, p.bottom + pad);
    let typed = p.rest + p.shift - p.start;
    // A letter's ink can reach a little past its box (the arm of a "y"): the row is taken to end
    // that much later.
    let row_end = p.row_end + (p.em[1] - p.em[0]) * 0.15;
    // What lies after the row's end: background, brought in where letters were removed.
    let after = row_end + (-p.shift).max(0.0);
    // Covers x0 to x1 of the row with the background between two words of the row, side by
    // side.
    let fill = |x0: f64, x1: f64, [g0, g1]: [f64; 2]| {
        let step = snap(g1 - g0).max(1.0 / k);
        let mut x = x0;
        while x < x1 {
            let end = (x + step).min(x1);
            copy(g0, g0 + (end - x), top, bottom, x - g0, 0.0, f64::INFINITY);
            x = end;
        }
    };
    if let (Some(spread), Some(gap)) = (&p.spread, p.gap) {
        // A justified row: its words move apart or together, its edges stay.
        let [f0, f1] = spread.fill;
        fill(f0, f1, gap);
        for &([x0, x1], dx) in &spread.pieces {
            if x1 > f0 {
                copy(x0, x1, top, bottom, dx, 0.0, f64::INFINITY);
            }
        }
    } else {
        // Under the typed letters: the background between two words of the row.
        if typed > 0.0 {
            match p.gap {
                Some(gap) => fill(p.start, p.start + typed, gap),
                None if after + typed <= width_pt => {
                    copy(
                        after,
                        after + typed,
                        top,
                        bottom,
                        p.start - after,
                        0.0,
                        f64::INFINITY,
                    );
                }
                None => {}
            }
        }
        copy(
            p.rest,
            after,
            top,
            bottom,
            p.shift,
            0.0,
            p.limit.max(row_end),
        );
    }
    let baseline = p.em[0] + 0.8 * (p.em[1] - p.em[0]);
    let draw_text = |ch: char, format: &Format, x: f64| {
        if cr.save().is_err() {
            return;
        }
        select_system_font(cr, family, format, format.size * k);
        // Grey edges, as the engine draws: coloured ones would show on a picture.
        if let Ok(mut options) = gtk::cairo::FontOptions::new() {
            options.set_antialias(gtk::cairo::Antialias::Gray);
            cr.set_font_options(&options);
        }
        let [r, g, b] = format.color;
        cr.set_source_rgb(r, g, b);
        cr.move_to(snap(x) * k, baseline * k);
        let _ = cr.show_text(ch.encode_utf8(&mut [0; 4]));
        let _ = cr.restore();
    };
    // The background between the row's words, to tell whether a letter copied from elsewhere
    // brings the same background along (a letter at the edge of a coloured box would not).
    let background = p.gap.and_then(|[g0, g1]| {
        pixel_of(surface, (g0 + g1) / 2.0 * sp, (p.top + p.bottom) / 2.0 * sp)
    });
    let same_background = |from: [f64; 4]| {
        let Some(want) = background else { return true };
        let inset = 1.0 / sp;
        [
            (from[0] + inset, from[1] + inset),
            (from[2] - inset, from[1] + inset),
            (from[0] + inset, from[3] - inset),
            (from[2] - inset, from[3] - inset),
        ]
        .iter()
        .all(|&(x, y)| {
            pixel_of(surface, x * sp, y * sp)
                .is_some_and(|got| got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 24))
        })
    };
    for glyph in &p.glyphs {
        match glyph {
            PreviewGlyph::Copy { from, x, .. } if same_background(*from) => {
                let pad = (from[3] - from[1]) * 0.06;
                copy(
                    from[0],
                    from[2],
                    from[1] - pad,
                    from[3] + pad,
                    x - from[0],
                    p.em[0] - from[1],
                    f64::INFINITY,
                );
            }
            // Drawn at the copied letter's place, so the letters after it stay where they go.
            PreviewGlyph::Copy { ch, format, x, .. } | PreviewGlyph::Draw { ch, format, x } => {
                draw_text(*ch, format, *x);
            }
        }
    }
}

/// Picks the system font closest to `family` and `format` (bold, italic) at `size` for drawing
/// on `cr`: the family itself when it is installed, otherwise the system's sans-serif font.
fn select_system_font(cr: &gtk::cairo::Context, family: &str, format: &Format, size: f64) {
    use gtk::cairo::{FontSlant, FontWeight};
    let slant = if format.italic {
        FontSlant::Italic
    } else {
        FontSlant::Normal
    };
    let weight = if format.bold {
        FontWeight::Bold
    } else {
        FontWeight::Normal
    };
    let family = if family.is_empty() { "Sans" } else { family };
    cr.select_font_face(family, slant, weight);
    cr.set_font_size(size);
}

/// How far the system font closest to `family` and `format` moves on after `ch`, in points.
fn system_font_advance(cr: &gtk::cairo::Context, family: &str, ch: char, format: &Format) -> f64 {
    if cr.save().is_err() {
        return format.size * 0.5;
    }
    cr.identity_matrix();
    select_system_font(cr, family, format, format.size);
    // The font's own width: rounded to whole pixels, as for text on a screen, the cursor would
    // move once more when the engine's picture comes.
    if let Ok(mut options) = gtk::cairo::FontOptions::new() {
        options.set_hint_metrics(gtk::cairo::HintMetrics::Off);
        options.set_hint_style(gtk::cairo::HintStyle::None);
        cr.set_font_options(&options);
    }
    let advance = cr
        .text_extents(ch.encode_utf8(&mut [0; 4]))
        .map_or(format.size * 0.5, |e| e.x_advance());
    let _ = cr.restore();
    advance
}

/// The engine's picture of a page as a texture GTK can show.
fn texture_of(result: RenderedPage) -> gdk::Texture {
    let (width, height) = (result.width, result.height);
    let bytes = glib::Bytes::from_owned(result.rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &bytes,
        width as usize * 4,
    )
    .upcast()
}

/// The scroll position that brings the span from `start` to `end` into the window part from
/// `value` to `value + size`: unchanged when the span is already inside it with a margin,
/// otherwise the span is put `fraction` of the way across (a third down, or the middle). A
/// span larger than the window shows its start.
fn into_view(value: f64, size: f64, start: f64, end: f64, fraction: f64) -> f64 {
    if size <= 0.0 {
        return value;
    }
    let margin = (size * 0.1).min(40.0);
    if start >= value + margin && end <= value + size - margin {
        return value;
    }
    let length = end - start;
    if length >= size - 2.0 * margin {
        return start - margin.min((size - length).max(0.0));
    }
    start - (size - length) * fraction
}

/// The pages that overlap the strip from `top` to `bottom`. `spans` holds each page's top edge
/// and height, in order.
fn visible_pages(spans: &[(f64, f64)], top: f64, bottom: f64) -> Range<usize> {
    let first = spans.partition_point(|&(t, h)| t + h < top);
    let end = spans.partition_point(|&(t, _)| t <= bottom);
    first..end.max(first)
}

fn widen(range: &Range<usize>, by: usize, count: usize) -> Range<usize> {
    range.start.saturating_sub(by)..(range.end + by).min(count)
}

/// Visible pages first, then the pages around them, nearest first.
fn wanted_order(visible: &Range<usize>, ahead: usize, count: usize) -> Vec<usize> {
    let mut order: Vec<usize> = visible.clone().collect();
    for step in 1..=ahead {
        if visible.end + step - 1 < count {
            order.push(visible.end + step - 1);
        }
        if visible.start >= step {
            order.push(visible.start - step);
        }
    }
    order
}

/// The first page of the spread that holds page `page`: itself, except in the double view,
/// where pages are paired 0-1, 2-3, ...
fn spread_start(page: usize, mode: ViewMode) -> usize {
    match mode {
        ViewMode::Double => page - page % 2,
        _ => page,
    }
}

/// The pages the single or double view shows when page `page` is current.
fn spread(page: usize, count: usize, mode: ViewMode) -> Range<usize> {
    if count == 0 {
        return 0..0;
    }
    let start = spread_start(page.min(count - 1), mode);
    let width = if mode == ViewMode::Double { 2 } else { 1 };
    start..(start + width).min(count)
}

/// Where "next" goes from page `current`: the next page, or in the double view the next
/// spread; at the end it stays.
fn next_target(current: usize, count: usize, mode: ViewMode) -> usize {
    let step = if mode == ViewMode::Double { 2 } else { 1 };
    let start = spread_start(current, mode);
    if start + step < count {
        start + step
    } else {
        start
    }
}

/// Where "previous" goes from page `current`; at the start it stays.
fn prev_target(current: usize, mode: ViewMode) -> usize {
    let step = if mode == ViewMode::Double { 2 } else { 1 };
    spread_start(current, mode).saturating_sub(step)
}

/// How much of the cursor shows `since` its blink started, and how long until that changes. It
/// stays lit for half a second, then goes round once a second: fades out, is gone, fades in and
/// is lit, as in Google Docs. Without `fades` it goes and comes at once.
fn blink_light(since: Duration, fades: bool) -> (f64, Duration) {
    const LIT: u64 = 500;
    const ROUND: u64 = 1000;
    const FADE: u64 = 130;
    const BACK: u64 = 500;
    const FRAME: u64 = 16;
    let since = since.as_millis() as u64;
    let wait = Duration::from_millis;
    if since < LIT {
        return (1.0, wait(LIT - since));
    }
    let at = (since - LIT) % ROUND;
    let fade = if fades { FADE } else { 0 };
    let part = |from: u64| (at - from) as f64 / FADE as f64;
    if at < fade {
        (1.0 - part(0), wait(FRAME))
    } else if at < BACK {
        (0.0, wait(BACK - at))
    } else if at < BACK + fade {
        (part(BACK), wait(FRAME))
    } else {
        (1.0, wait(ROUND - at))
    }
}

/// One zoom step larger or smaller, inside the limits.
fn step_zoom(factor: f64, larger: bool) -> f64 {
    let next = if larger {
        factor * ZOOM_STEP
    } else {
        factor / ZOOM_STEP
    };
    next.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The zoom (1.0 is 100 %) at which pages of `sizes` (in points) fit a window part of
/// `width` x `height` screen pixels: in the scrolling view the width most pages have fits
/// the width (wider pages, such as a cover spread, are then reached by scrolling sideways);
/// otherwise the pages side by side, with the gap between them, fit both ways.
fn fit_zoom(mode: ViewMode, sizes: &[(f64, f64)], width: f64, height: f64) -> f64 {
    let widest = sizes.iter().map(|s| s.0).fold(0.0, f64::max);
    let tallest = sizes.iter().map(|s| s.1).fold(0.0, f64::max);
    let total: f64 = sizes.iter().map(|s| s.0).sum();
    if widest <= 0.0 || tallest <= 0.0 {
        return 1.0;
    }
    let per_point = match mode {
        ViewMode::Scroll => width / common_width(sizes),
        _ => {
            let gaps = f64::from(GAP) * (sizes.len().saturating_sub(1)) as f64;
            ((width - gaps) / total).min(height / tallest)
        }
    };
    (per_point / PX_PER_POINT).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The page width (in points) that most of `sizes` have, widths counting as equal when they
/// round to the same whole point; with a tie the wider one. 0 for no pages.
fn common_width(sizes: &[(f64, f64)]) -> f64 {
    let mut counts: Vec<(i64, usize, f64)> = Vec::new();
    for &(w, _) in sizes {
        let key = w.round() as i64;
        match counts.iter_mut().find(|c| c.0 == key) {
            Some(c) => c.1 += 1,
            None => counts.push((key, 1, w)),
        }
    }
    counts
        .iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
        .map_or(0.0, |c| c.2)
}

/// The page under the line `y` of the scrolling view's column; a gap counts with the page
/// below it, and above the first or below the last page counts as that page. `spans` holds
/// each page's top edge and height, in order.
fn page_at(spans: &[(f64, f64)], y: f64) -> usize {
    spans
        .partition_point(|&(t, h)| t + h < y)
        .min(spans.len().saturating_sub(1))
}

/// The area of the document's largest page, in square points.
fn largest_area(pages: &[Page]) -> f64 {
    pages
        .iter()
        .map(|p| p.width_pt * p.height_pt)
        .fold(0.0, f64::max)
}

/// The device pixels per point pages are drawn at: as asked, unless the largest page (of
/// `largest` square points) would then have more than [`MAX_PAGE_PIXELS`].
fn render_scale(asked: f64, largest: f64) -> f32 {
    let most = if largest > 0.0 {
        (MAX_PAGE_PIXELS / largest).sqrt()
    } else {
        asked
    };
    asked.min(most) as f32
}

/// How many pages around the visible ones are drawn ahead and kept, for pictures of
/// `page_bytes` each: as many as [`AHEAD`] and [`KEEP`] say, fewer when that would pass
/// [`PICTURE_BUDGET`], but always at least one each way.
fn reach(page_bytes: f64) -> (usize, usize) {
    let pages = if page_bytes > 0.0 {
        (PICTURE_BUDGET / page_bytes) as usize
    } else {
        usize::MAX
    };
    let keep = (pages.saturating_sub(1) / 2).clamp(1, KEEP);
    (AHEAD.min(keep), keep)
}

#[cfg(test)]
mod tests {
    #[test]
    fn split_files_are_numbered_and_never_take_a_name_in_use() {
        let folder = Path::new("/f");
        let names = |taken: &[&str]| -> Vec<PathBuf> {
            super::part_paths(folder, "Book", 2, |p| {
                taken.iter().any(|t| p == folder.join(t))
            })
        };
        assert_eq!(
            names(&[]),
            ["/f/Book-1.pdf", "/f/Book-2.pdf"].map(PathBuf::from)
        );
        // One name in use moves the whole set on, so the files stay together.
        assert_eq!(
            names(&["Book-2.pdf"]),
            ["/f/Book (2)-1.pdf", "/f/Book (2)-2.pdf"].map(PathBuf::from)
        );
        assert_eq!(
            names(&["Book-1.pdf", "Book (2)-1.pdf"]),
            ["/f/Book (3)-1.pdf", "/f/Book (3)-2.pdf"].map(PathBuf::from)
        );
    }

    use super::*;

    #[test]
    fn replace_all_says_why_matches_were_left() {
        use pdfcraft_engine::find_replace::Skip;
        let mut skipped = std::collections::BTreeMap::new();
        assert_eq!(replace_all_summary(8, &skipped), "Replaced 8 matches");
        skipped.insert(Skip::ScannedText, 3);
        skipped.insert(Skip::SpansParagraphs, 1);
        assert_eq!(
            replace_all_summary(8, &skipped),
            "Replaced 8 of 12 matches. Left as they are: 1 running across two paragraphs and \
             3 on scanned pages"
        );
        skipped.clear();
        skipped.insert(Skip::Refused, 1);
        assert_eq!(
            replace_all_summary(0, &skipped),
            "No matches replaced. Left as they are: 1 in a paragraph that can't be changed here"
        );
    }

    #[test]
    fn engine_refusals_are_said_in_plain_words() {
        assert_eq!(
            in_plain_words(
                "the edit was not applied: the rewritten page would not show the paragraph's \
                 text as typed (letters missing or off the page: \".1456\"; letters doubled: \"\")"
            ),
            "This change can't be made here: some letters would be lost or fall off the page."
        );
        assert_eq!(
            in_plain_words(
                "this text needs PdfCraft's Hebrew fallback font (Noto Sans Hebrew), which this \
                 build doesn't include (to build it in, set CRAFT_FONTS_DIR to a checkout)"
            ),
            "This text can't be typed here: Redsnout Editor has no font for Hebrew letters."
        );
        assert_eq!(
            in_plain_words(
                "the Inter fallback font has no glyph for \u{F0F5} (U+F0F5), and no \
                 fallback face covers the text; choose a font that has it"
            ),
            "No font found for a symbol in this text. Choose a stand-in font in More Formatting."
        );
        assert_eq!(
            in_plain_words("the Noto fallback font has no glyph for U+0416"),
            "No font found for “Ж”. Choose a stand-in font in More Formatting."
        );
        assert_eq!(
            in_plain_words(
                "a picture beside the text reaches across where the text would part, so the \
                 text can't make room"
            ),
            "The text can't move out from under this picture: another picture beside the text \
             is in the way."
        );
        assert_eq!(
            in_plain_words(
                "the edit was not applied: a box or a table's rule runs through the text the \
                 picture covers, so the text can't make room"
            ),
            "The text can't move out from under this picture: a box or the lines of a table run \
             through it."
        );
        assert_eq!(
            in_plain_words(
                "complex text in Jeezah needs its complete source TrueType/OpenType font; use \
                 Load font to keep it"
            ),
            "“Jeezah” is not whole in this file. To type here, choose Load Font in the font menu \
             and pick its .ttf or .otf file."
        );
        assert_eq!(
            in_plain_words("the picture is in front of the text: why"),
            "The picture is in front of the text: why"
        );
    }

    /// Three pages of height 100 with gaps of 10: tops at 10, 120, 230.
    const SPANS: [(f64, f64); 3] = [(10.0, 100.0), (120.0, 100.0), (230.0, 100.0)];

    #[test]
    fn a_line_with_only_a_marker_is_found() {
        assert_eq!(marker_only("•"), Some(None));
        assert_eq!(marker_only("• "), Some(None));
        assert_eq!(marker_only("➡ "), Some(None));
        assert_eq!(marker_only("12. "), Some(Some(12)));
        assert_eq!(marker_only("3."), Some(Some(3)));
        assert_eq!(marker_only("• One"), None);
        assert_eq!(marker_only("3.5"), None);
        assert_eq!(marker_only(""), None);
    }

    #[test]
    fn line_ends_after_the_last_letter_are_counted() {
        assert_eq!(end_rows("a b"), 0);
        assert_eq!(end_rows("a b\n"), 1);
        assert_eq!(end_rows("a b\n \n\n"), 3);
        assert_eq!(end_rows("a\nb"), 0);
    }

    #[test]
    fn visible_pages_at_top() {
        assert_eq!(visible_pages(&SPANS, 0.0, 50.0), 0..1);
    }

    #[test]
    fn visible_pages_across_a_gap() {
        assert_eq!(visible_pages(&SPANS, 100.0, 125.0), 0..2);
    }

    #[test]
    fn visible_pages_in_a_gap_only() {
        assert_eq!(visible_pages(&SPANS, 111.0, 115.0), 1..1);
    }

    #[test]
    fn visible_pages_at_bottom() {
        assert_eq!(visible_pages(&SPANS, 300.0, 400.0), 2..3);
    }

    #[test]
    fn wanted_order_puts_visible_pages_first() {
        assert_eq!(wanted_order(&(3..5), 2, 10), vec![3, 4, 5, 2, 6, 1]);
    }

    #[test]
    fn wanted_order_stays_inside_the_document() {
        assert_eq!(wanted_order(&(0..1), 2, 2), vec![0, 1]);
    }

    #[test]
    fn on_box_accepts_either_corner_order_and_a_little_slack() {
        let rect = [100.0, 500.0, 300.0, 400.0];
        assert!(on_box(rect, 200.0, 450.0));
        assert!(on_box(rect, 99.0, 501.0));
        assert!(!on_box(rect, 200.0, 505.0));
        assert!(!on_box(rect, 95.0, 450.0));
    }

    #[test]
    fn widen_stays_inside_the_document() {
        assert_eq!(widen(&(1..2), 6, 4), 0..4);
    }

    #[test]
    fn double_view_pairs_pages_from_the_first() {
        assert_eq!(spread(0, 5, ViewMode::Double), 0..2);
        assert_eq!(spread(3, 5, ViewMode::Double), 2..4);
        // An odd last page stands alone.
        assert_eq!(spread(4, 5, ViewMode::Double), 4..5);
        assert_eq!(spread(9, 5, ViewMode::Double), 4..5);
        assert_eq!(spread(3, 5, ViewMode::Single), 3..4);
        assert_eq!(spread(0, 0, ViewMode::Double), 0..0);
    }

    #[test]
    fn next_and_previous_move_by_a_spread_in_the_double_view() {
        assert_eq!(next_target(0, 5, ViewMode::Double), 2);
        assert_eq!(next_target(3, 5, ViewMode::Double), 4);
        assert_eq!(next_target(4, 5, ViewMode::Double), 4);
        assert_eq!(next_target(2, 4, ViewMode::Double), 2);
        assert_eq!(prev_target(5, ViewMode::Double), 2);
        assert_eq!(prev_target(1, ViewMode::Double), 0);
    }

    #[test]
    fn next_and_previous_stay_inside_the_document() {
        assert_eq!(next_target(3, 5, ViewMode::Single), 4);
        assert_eq!(next_target(4, 5, ViewMode::Scroll), 4);
        assert_eq!(prev_target(0, ViewMode::Scroll), 0);
        assert_eq!(prev_target(4, ViewMode::Single), 3);
    }

    #[test]
    fn the_cursor_stays_lit_half_a_second_then_fades_out_and_in_once_a_second() {
        let light = |ms: u64| blink_light(Duration::from_millis(ms), true);
        assert_eq!(light(0), (1.0, Duration::from_millis(500)));
        assert!((light(565).0 - 0.5).abs() < 1e-9);
        assert_eq!(light(700), (0.0, Duration::from_millis(300)));
        assert!((light(1065).0 - 0.5).abs() < 1e-9);
        assert_eq!(light(1200), (1.0, Duration::from_millis(300)));
        assert_eq!(light(700), light(1700));
        // Without animations: on or off, never between.
        let hard = |ms: u64| blink_light(Duration::from_millis(ms), false);
        assert_eq!(hard(510), (0.0, Duration::from_millis(490)));
        assert_eq!(hard(1010), (1.0, Duration::from_millis(490)));
    }

    #[test]
    fn line_ends_typed_first_take_the_caret_down() {
        let page = |kind| NewBox {
            rect_view: [72.0, 72.0, 523.0, 770.0],
            family: FontFamily::Helvetica,
            size: 12.0,
            kind,
        };
        assert_eq!(page(BoxKind::Page).caret(""), [72.0, 72.0, 72.0, 84.0]);
        let third = page(BoxKind::Page).caret("\n\n\n");
        assert!((third[1] - 115.2).abs() < 1e-9, "{third:?}");
        // The rows past the foot are for the next page.
        let last = page(BoxKind::Page).caret(&"\n".repeat(70));
        assert!(last[1] > 750.0 && last[3] <= 770.0, "{last:?}");
    }

    #[test]
    fn zoom_steps_and_stops_at_the_limits() {
        assert!((step_zoom(1.0, true) - 1.25).abs() < 1e-9);
        assert!((step_zoom(1.0, false) - 0.8).abs() < 1e-9);
        assert_eq!(step_zoom(4.5, true), MAX_ZOOM);
        assert_eq!(step_zoom(0.3, false), MIN_ZOOM);
    }

    #[test]
    fn fit_in_the_scrolling_view_fits_the_most_common_width_to_the_width() {
        // 600 pt is 800 px at 100 %. Old rule: the widest page (here a tie, so the wider
        // one, 600 pt) fit the width, which gives 0.5; with two 300 pt pages against one
        // 600 pt page the 300 pt width is the common one and gives 1.0.
        let tie = [(600.0, 800.0), (300.0, 900.0)];
        assert!((fit_zoom(ViewMode::Scroll, &tie, 400.0, 100.0) - 0.5).abs() < 1e-9);
        let book = [(600.0, 800.0), (300.0, 900.0), (300.0, 900.0)];
        assert!((fit_zoom(ViewMode::Scroll, &book, 400.0, 100.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_common_width_is_the_most_frequent_and_the_wider_in_a_tie() {
        assert_eq!(common_width(&[]), 0.0);
        assert_eq!(
            common_width(&[(500.0, 1.0), (500.4, 1.0), (900.0, 1.0)]),
            500.0
        );
        assert_eq!(common_width(&[(300.0, 1.0), (600.0, 1.0)]), 600.0);
        assert_eq!(common_width(&[(612.0, 1.0); 3]), 612.0);
    }

    #[test]
    fn fit_in_the_single_view_fits_the_page_both_ways() {
        let sizes = [(600.0, 800.0)];
        // 800 pt high is 1066.7 px at 100 %; 533.3 px of height gives 50 %.
        let zoom = fit_zoom(ViewMode::Single, &sizes, 2000.0, 800.0 * PX_PER_POINT / 2.0);
        assert!((zoom - 0.5).abs() < 1e-9);
    }

    #[test]
    fn fit_in_the_double_view_leaves_the_gap_between_the_pages() {
        let sizes = [(600.0, 800.0), (600.0, 800.0)];
        let width = 1200.0 * PX_PER_POINT + f64::from(GAP);
        let zoom = fit_zoom(ViewMode::Double, &sizes, width, 10_000.0);
        assert!((zoom - 1.0).abs() < 1e-9);
    }

    #[test]
    fn fit_stays_inside_the_zoom_limits() {
        let sizes = [(600.0, 800.0)];
        assert_eq!(fit_zoom(ViewMode::Single, &sizes, 10.0, 10.0), MIN_ZOOM);
        assert_eq!(fit_zoom(ViewMode::Scroll, &sizes, 1e6, 1e6), MAX_ZOOM);
    }

    #[test]
    fn page_at_counts_a_gap_with_the_page_below() {
        assert_eq!(page_at(&SPANS, 0.0), 0);
        assert_eq!(page_at(&SPANS, 50.0), 0);
        assert_eq!(page_at(&SPANS, 115.0), 1);
        assert_eq!(page_at(&SPANS, 1000.0), 2);
        assert_eq!(page_at(&[], 10.0), 0);
    }

    #[test]
    fn render_scale_is_capped_for_huge_pictures() {
        assert_eq!(render_scale(2.0, 600.0 * 800.0), 2.0);
        let capped = f64::from(render_scale(100.0, 600.0 * 800.0));
        assert!((capped * capped * 600.0 * 800.0 - MAX_PAGE_PIXELS).abs() < 1000.0);
    }

    #[test]
    fn a_match_in_sight_does_not_scroll() {
        assert_eq!(into_view(100.0, 600.0, 300.0, 320.0, 1.0 / 3.0), 100.0);
    }

    #[test]
    fn a_match_out_of_sight_comes_a_third_down() {
        // Below the window: its top lands (600 - 20) / 3 below the window's top.
        let value = into_view(0.0, 600.0, 1000.0, 1020.0, 1.0 / 3.0);
        assert!((value - (1000.0 - 580.0 / 3.0)).abs() < 1e-9);
        // Above it, and just under the edge (inside the margin) counts as out of sight.
        assert!(into_view(500.0, 600.0, 100.0, 120.0, 0.5) < 100.0);
        assert!(into_view(0.0, 600.0, 590.0, 599.0, 0.5) > 0.0);
    }

    #[test]
    fn a_match_larger_than_the_window_shows_its_start() {
        assert_eq!(into_view(0.0, 100.0, 500.0, 700.0, 0.5), 500.0);
        assert_eq!(into_view(7.0, 0.0, 500.0, 700.0, 0.5), 7.0);
    }

    #[test]
    fn a_match_over_two_lines_is_bounded_by_both() {
        let hit = vec![[40.0, 0.0, 90.0, 12.0], [0.0, 20.0, 50.0, 32.0]];
        assert_eq!(hit_bounds(&hit), Some([0.0, 0.0, 90.0, 32.0]));
        assert_eq!(hit_bounds(&Vec::new()), None);
    }

    #[test]
    fn the_frame_layer_holds_the_frame_and_its_handles_and_stays_on_the_page() {
        // A picture in the middle of a page 600 by 800 pixels, two pixels to the point.
        let [left, top, width, height] = frame_area([100.0, 50.0, 200.0, 150.0], 2.0, 600.0, 800.0);
        let reach = HANDLE.ceil() as i32;
        assert!(left <= 200 - reach && top <= 100 - reach);
        assert!(left + width >= 400 + reach && top + height >= 300 + reach);
        // Far smaller than the page: that is what makes a drag cheap to draw.
        assert!(width < 300 && height < 300);
        // A picture hanging over the page's corner: the layer ends at the page's edges.
        let [left, top, width, height] =
            frame_area([-20.0, -20.0, 400.0, 500.0], 2.0, 600.0, 800.0);
        assert_eq!((left, top, width, height), (0, 0, 600, 800));
        // One wholly off the page still gets a layer, inside the page.
        let [left, top, width, height] =
            frame_area([400.0, 500.0, 450.0, 550.0], 2.0, 600.0, 800.0);
        assert!(left + width <= 600 && top + height <= 800 && width >= 1 && height >= 1);
        // A box given with its corners the other way round is the same box.
        assert_eq!(
            frame_area([200.0, 150.0, 100.0, 50.0], 2.0, 600.0, 800.0),
            frame_area([100.0, 50.0, 200.0, 150.0], 2.0, 600.0, 800.0)
        );
    }

    #[test]
    fn a_picture_is_cut_into_a_row_for_each_thread() {
        let tiles = part_tiles(965, 1350, 7);
        assert_eq!(tiles.len(), 7);
        assert!(tiles.iter().all(|t| t.x == 0 && t.w == 965));
        // The rows follow each other without a gap and end at the picture's bottom edge.
        let mut y = 0;
        for t in &tiles {
            assert_eq!(t.y, y);
            y += t.h;
        }
        assert_eq!(y, 1350);
    }

    #[test]
    fn a_low_picture_gets_fewer_rows_and_a_huge_one_stays_inside_the_engines_limit() {
        assert_eq!(part_tiles(300, 200, 7).len(), 2);
        assert_eq!(part_tiles(300, 50, 7).len(), 1);
        let tiles = part_tiles(9000, 9000, 2);
        assert!(tiles.iter().all(|t| t.w <= MAX_PART && t.h <= MAX_PART));
        let area: u64 = tiles.iter().map(|t| u64::from(t.w) * u64::from(t.h)).sum();
        assert_eq!(area, 9000 * 9000, "the parts cover the picture once");
    }

    #[test]
    fn the_parts_of_a_picture_are_put_together_in_their_places() {
        let mut parts = Parts::new(1.0, 3, 4, 200, 2);
        assert_eq!(parts.tiles.len(), 2);
        let part = |parts: &Parts, i: usize, word: u32| {
            let tile = parts.tiles[i];
            RenderedPage {
                request: RenderRequest {
                    page: 5,
                    scale: 1.0,
                    tile: Some(tile),
                    ..Default::default()
                },
                width: tile.w,
                height: tile.h,
                rgba: vec![word; (tile.w * tile.h) as usize].into(),
                error: None,
                text: None,
                warnings: Vec::new(),
                millis: 0,
            }
        };
        // The lower part first: nothing is whole yet, and the same part twice counts once.
        assert!(parts.take(part(&parts, 1, 0x2222_2222)).is_none());
        assert!(parts.take(part(&parts, 1, 0x2222_2222)).is_none());
        let whole = parts.take(part(&parts, 0, 0x1111_1111)).expect("whole");
        assert_eq!((whole.width, whole.height, whole.request.page), (4, 200, 5));
        assert_eq!(whole.request.tile, None);
        let words = whole.rgba.into_words();
        assert_eq!(words.len(), 800);
        assert!(words[..400].iter().all(|w| *w == 0x1111_1111));
        assert!(words[400..].iter().all(|w| *w == 0x2222_2222));
    }

    #[test]
    fn fewer_pages_are_kept_when_pictures_are_large() {
        // A letter page at 100 % on a normal screen: about 3.4 MB.
        assert_eq!(reach(3.4e6), (AHEAD, KEEP));
        assert_eq!(reach(100e6), (1, 1));
        assert_eq!(reach(30e6), (2, 3));
    }

    #[test]
    fn paste_normalization_preserves_newlines_and_expands_tabs() {
        assert_eq!(
            normalize_pasted_text("Line 1\r\nLine 2\r\tTabbed\nEnd"),
            "Line 1\nLine 2\n    Tabbed\nEnd"
        );
    }

    /// Looks set in an earlier visit are known again, so their buttons show and can undo them.
    #[test]
    fn the_looks_of_a_reopened_paragraph_are_read_back() {
        use pdfcraft_engine::{TextRenderMode, TextScript};
        for bytes in crate::testpdf::sources("15_academic_tracemonkey.pdf") {
            let (mut s, id) = open_session("a.pdf", Arc::new(bytes), None).unwrap();
            let text = s.get(id).unwrap().text_blocks(0)[0].reflow_text.clone();
            let range = |range, look: fn(&mut pdfcraft_engine::RangeStyle)| {
                let mut r = pdfcraft_engine::RangeStyle {
                    range,
                    ..Default::default()
                };
                look(&mut r);
                r
            };
            let style = pdfcraft_engine::BlockStyle {
                ranges: vec![
                    range(0..2, |r| r.underline = Some(true)),
                    range(2..4, |r| r.strikethrough = Some(true)),
                    range(4..5, |r| r.script = Some(TextScript::Superscript)),
                    range(6..8, |r| r.render_mode = Some(TextRenderMode::Stroke)),
                ],
                ..Default::default()
            };
            let edit = Edit::EditTextBlock {
                page: 0,
                block: 0,
                text,
                style,
            };
            s.apply(id, edit).unwrap();
            let saved = s.save_bytes(id).unwrap();
            let (s, id) = open_session("a.pdf", saved, None).unwrap();
            let doc = s.get(id).unwrap();
            let (_, looks, _) = block_draft(&doc.text_blocks(0)[0], &doc.text_lines(0));
            let is = |f: &Format| (f.underline, f.strikethrough, f.script, f.render_mode);
            let (up, normal) = (TextScript::Superscript, TextScript::Normal);
            let (fill, line) = (TextRenderMode::Fill, TextRenderMode::Stroke);
            assert_eq!(is(&looks[0]), (true, false, normal, fill));
            assert_eq!(is(&looks[2]), (false, true, normal, fill));
            assert_eq!(is(&looks[4]), (false, false, up, fill));
            assert_eq!(is(&looks[6]), (false, false, normal, line));
            assert_eq!(is(&looks[9]), (false, false, normal, fill));
        }
    }

    #[test]
    fn rich_clipboard_html_escapes_and_emits_styles() {
        let bold = Format {
            bold: true,
            underline: true,
            color: [1.0, 0.0, 0.0],
            size: 14.0,
            ..Format::default()
        };
        let html = build_clip_html(
            "A&B\nC",
            &[
                bold.clone(),
                bold.clone(),
                bold,
                Format::default(),
                Format::default(),
            ],
        );
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("font-weight:bold;"));
        assert!(html.contains("text-decoration:underline;"));
        assert!(html.contains("color:#ff0000;"));
        assert!(html.contains("<br>"));
    }
}
