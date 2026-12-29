//! The pages as small pictures: one column in the side panel, or a grid that fills the window
//! (see `organize.rs`), with the page tools both offer (add, insert, move, rotate, copy, delete,
//! save as a new file).
//!
//! It keeps no copy of the document. It asks the page view for small pictures of the pages that
//! can be seen, keeps a limited number of those pictures, and tells the page view what to do
//! with the pages that are selected.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::headfoot::{self, Answer, HeadFoot};
use crate::pagemap::{self, PageMap};
use crate::pages::{OrganizeStep, PageView};
use crate::pagesetup;
use crate::peek::{self, Peek};
use crate::preview::Rect;

/// How wide a thumbnail is in the side panel, and in the grid until it is zoomed, in logical
/// pixels.
const THUMB_WIDTH: i32 = 150;
/// The widths the grid's thumbnails can be zoomed to.
const WIDTHS: [i32; 7] = [80, 110, THUMB_WIDTH, 200, 270, 360, 480];
/// A page's height over its width until its picture shows the real shape (A4).
const DEFAULT_RATIO: f64 = 1.414;
/// Pictures are drawn a little larger than shown, so they stay sharp.
const OVERSAMPLE: f64 = 1.5;
/// The most pictures kept at once, in the side panel and in the grid (which shows more).
const CACHE_MAX: usize = 60;
const GRID_CACHE_MAX: usize = 200;
/// How long scrolling must pause before pictures are asked for.
const PAUSE: Duration = Duration::from_millis(60);
/// How long the pages must stay unchanged (typing paused) before the pictures of the pages that
/// changed are drawn again; until then the old pictures stay, so the list neither flickers nor
/// takes the engine's time from the page being typed on.
const SETTLE: Duration = Duration::from_millis(400);
/// How often in a row the list is looked at again when its new rows have no place yet.
const RETRIES: u8 = 20;

/// Whether a row spanning `top` to `bottom` (in the list's own window, 0 being its top edge)
/// is close enough to a window `height` tall to be worth a picture: on screen, or within half
/// a window of it.
fn near_view(top: f64, bottom: f64, height: f64) -> bool {
    bottom >= -height / 2.0 && top <= height * 1.5
}

/// A limited store of pictures by page. When it is over its limit, the oldest pictures go
/// first, but never one that is still wanted.
struct Cache<T> {
    max: usize,
    /// Oldest first.
    items: Vec<(usize, T)>,
}

impl<T: Clone> Cache<T> {
    fn new(max: usize) -> Self {
        Self {
            max,
            items: Vec::new(),
        }
    }

    fn get(&self, page: usize) -> Option<T> {
        self.items
            .iter()
            .find(|(p, _)| *p == page)
            .map(|(_, t)| t.clone())
    }

    fn insert(&mut self, page: usize, value: T) {
        self.remove(page);
        self.items.push((page, value));
    }

    fn remove(&mut self, page: usize) {
        self.items.retain(|(p, _)| *p != page);
    }

    fn clear(&mut self) {
        self.items.clear();
    }

    /// The pages were deleted, moved or added: pictures go with their pages, and the pictures
    /// of pages that are gone are let go.
    fn remap(&mut self, map: &PageMap) {
        self.items = std::mem::take(&mut self.items)
            .into_iter()
            .filter_map(|(page, value)| map.position_of(page).map(|new| (new, value)))
            .collect();
    }

    /// Drops the oldest pictures until at most `max` are left, sparing the pages `keep` holds.
    fn trim(&mut self, keep: &HashSet<usize>) {
        let mut over = self.items.len().saturating_sub(self.max);
        self.items.retain(|(p, _)| {
            if over > 0 && !keep.contains(p) {
                over -= 1;
                false
            } else {
                true
            }
        });
    }
}

type Told = Box<dyn Fn()>;
type Opened = Box<dyn Fn(usize)>;

/// Lets a drag draw a selection box only if it starts beside the pages. On a page it drags the
/// page: GTK waits a moment before it starts that, and the box would come first.
fn box_beside_pages(scroller: &gtk::ScrolledWindow, grid: &gtk::GridView) {
    let press = gtk::GestureClick::new();
    press.set_propagation_phase(gtk::PropagationPhase::Capture);
    let grid = grid.downgrade();
    press.connect_pressed(move |press, _, x, y| {
        let (Some(grid), Some(scroller)) = (grid.upgrade(), press.widget()) else {
            return;
        };
        let on_page = scroller
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .and_then(|widget| widget.ancestor(gtk::Overlay::static_type()))
            .is_some_and(|cell| cell.is_ancestor(&grid));
        grid.set_enable_rubberband(!on_page);
    });
    scroller.add_controller(press);
}

/// The next of the grid's widths up or down from `width`, if there is one.
fn next_width(width: i32, larger: bool) -> Option<i32> {
    if larger {
        WIDTHS.iter().copied().find(|&w| w > width)
    } else {
        WIDTHS.iter().rev().copied().find(|&w| w < width)
    }
}

/// The stock widget that lays the pages out.
#[derive(Clone)]
enum Rows {
    /// One page a row: the side panel, which follows the page being read.
    List(gtk::ListView),
    /// As many pages a row as fit: the Organize Pages view, which keeps its own selection.
    Grid(gtk::GridView),
}

impl Rows {
    fn widget(&self) -> &gtk::Widget {
        match self {
            Rows::List(list) => list.upcast_ref(),
            Rows::Grid(grid) => grid.upcast_ref(),
        }
    }

    fn scroll_to(&self, page: u32) {
        match self {
            Rows::List(list) => list.scroll_to(page, gtk::ListScrollFlags::NONE, None),
            // The keyboard goes along: Enter and the arrows start at the selected page.
            Rows::Grid(grid) => grid.scroll_to(page, gtk::ListScrollFlags::FOCUS, None),
        }
    }

    fn is_grid(&self) -> bool {
        matches!(self, Rows::Grid(_))
    }
}

/// One row of the thumbnail list that is on show.
struct Slot {
    /// The list's item; its position says which page the row shows.
    item: gtk::ListItem,
    frame: gtk::Box,
    picture: gtk::Picture,
}

/// The pages' thumbnails.
pub struct Pages {
    me: std::rc::Weak<Pages>,
    /// Told when other pages are selected.
    on_selection: RefCell<Option<Told>>,
    /// Told when a page is opened (a double click or Enter in the grid).
    on_open: RefCell<Option<Opened>>,
    view: std::rc::Weak<PageView>,
    list: Rows,
    /// One entry for each page; only how many there are counts.
    model: gtk::StringList,
    /// How wide the thumbnails are.
    width: Cell<i32>,
    scroller: gtk::ScrolledWindow,
    selection: gtk::MultiSelection,
    cache: RefCell<Cache<gdk::Texture>>,
    /// The rows that exist right now, by page.
    bound: RefCell<Vec<Slot>>,
    /// Each page's height over its width, once its picture has shown it.
    ratios: RefCell<HashMap<usize, f64>>,
    queued: Cell<bool>,
    /// How many times in a row the rows had no place yet.
    retries: Cell<u8>,
    /// True while the panel sets the marked row itself.
    syncing: Cell<bool>,
    /// The pages last asked for, so the same request is not made again.
    asked: RefCell<Vec<usize>>,
    /// Pages changed since the pages last settled: their pictures are out of date, but they are
    /// drawn again only once the changes pause.
    changed: RefCell<HashSet<usize>>,
    /// Pages whose kept pictures are out of date and are to be drawn again: they stay on show
    /// until the new ones arrive.
    outdated: RefCell<HashSet<usize>>,
    /// Counts the changes, so that only the wait after the latest one settles them.
    settle: Cell<u64>,
    /// The enlarged page of the arranger grid (see `peek.rs`), once `enable_peek` asked for
    /// it. The side panel has none.
    peek: RefCell<Option<Rc<Peek>>>,
    /// The wait before the page the pointer rests on grows.
    peek_timer: RefCell<Option<glib::SourceId>>,
    /// The sharp picture the enlarged page waits for: its page and width in device pixels.
    peek_wish: Cell<Option<(usize, i32)>>,
    /// The sharp picture last asked for with the thumbnails.
    peek_asked: Cell<Option<(usize, i32)>>,
    /// True while pages are dragged: no page grows then.
    dragging: Cell<bool>,
}

impl Pages {
    /// One column of pages, for the side panel.
    pub fn column(view: &Rc<PageView>) -> Rc<Self> {
        Self::new(view, |selection, factory| {
            Rows::List(
                gtk::ListView::builder()
                    .model(selection)
                    .factory(factory)
                    .single_click_activate(false)
                    .css_classes(["navigation-sidebar"])
                    .build(),
            )
        })
    }

    /// Many pages a row, for the Organize Pages view.
    pub fn grid(view: &Rc<PageView>) -> Rc<Self> {
        Self::new(view, |selection, factory| {
            Rows::Grid(
                gtk::GridView::builder()
                    .model(selection)
                    .factory(factory)
                    .min_columns(1)
                    .max_columns(40)
                    .enable_rubberband(true)
                    .css_classes(["page-grid"])
                    .build(),
            )
        })
    }

    fn new(
        view: &Rc<PageView>,
        rows: impl FnOnce(&gtk::MultiSelection, &gtk::SignalListItemFactory) -> Rows,
    ) -> Rc<Self> {
        let model = gtk::StringList::new(&[]);
        let selection = gtk::MultiSelection::new(Some(model.clone()));
        let factory = gtk::SignalListItemFactory::new();
        let list = rows(&selection, &factory);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(list.widget())
            .build();
        let cache_max = if list.is_grid() {
            GRID_CACHE_MAX
        } else {
            CACHE_MAX
        };
        let pages = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            on_selection: RefCell::new(None),
            on_open: RefCell::new(None),
            width: Cell::new(THUMB_WIDTH),
            model,
            view: Rc::downgrade(view),
            list,
            scroller,
            selection,
            cache: RefCell::new(Cache::new(cache_max)),
            bound: RefCell::new(Vec::new()),
            ratios: RefCell::new(HashMap::new()),
            queued: Cell::new(false),
            retries: Cell::new(0),
            syncing: Cell::new(false),
            asked: RefCell::new(Vec::new()),
            changed: RefCell::new(HashSet::new()),
            outdated: RefCell::new(HashSet::new()),
            settle: Cell::new(0),
            peek: RefCell::new(None),
            peek_timer: RefCell::new(None),
            peek_wish: Cell::new(None),
            peek_asked: Cell::new(None),
            dragging: Cell::new(false),
        });

        let me = Rc::downgrade(&pages);
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a list item");
            let picture = gtk::Picture::builder()
                .can_shrink(true)
                .content_fit(gtk::ContentFit::Fill)
                .build();
            let frame = gtk::Box::builder()
                .halign(gtk::Align::Center)
                .overflow(gtk::Overflow::Hidden)
                .css_classes(["card"])
                .build();
            frame.append(&picture);
            let number = gtk::Label::builder()
                .css_classes(["caption", "dim-label", "numeric"])
                .build();
            let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
            row.append(&frame);
            row.append(&number);
            let cell = gtk::Overlay::builder().child(&row).build();
            if me.upgrade().is_some_and(|pages| pages.list.is_grid()) {
                // Inside the cell, so that a page can also be dropped between two others.
                for set in [
                    gtk::Box::set_margin_top,
                    gtk::Box::set_margin_bottom,
                    gtk::Box::set_margin_start,
                    gtk::Box::set_margin_end,
                ] {
                    set(&row, 6);
                }
            }
            item.set_child(Some(&cell));
            Pages::allow_dragging(&me, &cell, &frame, item);
            Pages::allow_peeking(&me, &frame, item);
        });
        let me = Rc::downgrade(&pages);
        factory.connect_bind(move |_, item| {
            let (Some(pages), Some(item)) = (me.upgrade(), item.downcast_ref::<gtk::ListItem>())
            else {
                return;
            };
            pages.bind(item);
        });
        let me = Rc::downgrade(&pages);
        factory.connect_unbind(move |_, item| {
            let (Some(pages), Some(item)) = (me.upgrade(), item.downcast_ref::<gtk::ListItem>())
            else {
                return;
            };
            pages.bound.borrow_mut().retain(|slot| slot.item != *item);
        });

        // The page being read is marked until pages are chosen: a click selects, Ctrl+click
        // and Shift+click select several, and several stay selected while the view moves on.
        let me = Rc::downgrade(&pages);
        pages.selection.connect_selection_changed(move |_, _, _| {
            if let Some(pages) = me.upgrade()
                && !pages.syncing.get()
            {
                pages.selection_changed();
            }
        });
        // Scrolling, and the list growing as rows are laid out, change what is on show.
        let adjustment = pages.scroller.vadjustment();
        let me = Rc::downgrade(&pages);
        adjustment.connect_value_changed(move |_| {
            if let Some(pages) = me.upgrade() {
                pages.queue_update();
            }
        });
        let me = Rc::downgrade(&pages);
        adjustment.connect_changed(move |_| {
            if let Some(pages) = me.upgrade() {
                pages.queue_update();
            }
        });
        let me = Rc::downgrade(&pages);
        view.connect_thumbnail(move |page, texture| {
            if let Some(pages) = me.upgrade() {
                pages.arrived(page, texture);
            }
        });
        let me = Rc::downgrade(&pages);
        view.connect_page_changed(move |page| {
            if let Some(pages) = me.upgrade() {
                pages.changed.borrow_mut().insert(page);
                pages.asked.borrow_mut().retain(|&p| p != page);
                pages.settle_later();
            }
        });
        pages.connect_keys();
        if let Rows::Grid(grid) = &pages.list {
            box_beside_pages(&pages.scroller, grid);
            let me = Rc::downgrade(&pages);
            grid.connect_activate(move |_, page| {
                if let Some(pages) = me.upgrade()
                    && let Some(f) = pages.on_open.borrow().as_ref()
                {
                    f(page as usize);
                }
            });
        }
        // The pictures asked for while another list was on show were drawn for that one.
        let me = Rc::downgrade(&pages);
        pages.scroller.connect_map(move |_| {
            if let Some(pages) = me.upgrade() {
                pages.asked.borrow_mut().clear();
                pages.queue_update();
            }
        });
        pages
    }

    /// After the pages have stayed unchanged for a moment, the pictures of those that changed
    /// are drawn again.
    fn settle_later(&self) {
        let at = self.settle.get() + 1;
        self.settle.set(at);
        let me = self.me.clone();
        glib::timeout_add_local_once(SETTLE, move || {
            if let Some(pages) = me.upgrade()
                && pages.settle.get() == at
            {
                let changed = std::mem::take(&mut *pages.changed.borrow_mut());
                pages.outdated.borrow_mut().extend(changed);
                pages.update();
            }
        });
    }

    /// A new document: a row for each of its pages, and nothing remembered.
    pub fn load(&self, count: usize) {
        self.close_peek(false);
        self.changed.borrow_mut().clear();
        self.outdated.borrow_mut().clear();
        self.cache.borrow_mut().clear();
        self.ratios.borrow_mut().clear();
        self.asked.borrow_mut().clear();
        self.set_rows(count);
        self.show_current();
        self.queue_update();
    }

    fn width_in_pixels(&self) -> i32 {
        (f64::from(self.width.get()) * OVERSAMPLE * f64::from(self.scroller.scale_factor())).round()
            as i32
    }

    fn frame_height(&self, page: usize) -> i32 {
        let ratio = self
            .ratios
            .borrow()
            .get(&page)
            .copied()
            .unwrap_or(DEFAULT_RATIO);
        (f64::from(self.width.get()) * ratio).round().max(1.0) as i32
    }

    fn bind(&self, item: &gtk::ListItem) {
        let page = item.position() as usize;
        let Some(row) = item
            .child()
            .and_downcast::<gtk::Overlay>()
            .and_then(|cell| cell.child())
            .and_downcast::<gtk::Box>()
        else {
            return;
        };
        let (Some(frame), Some(number)) = (
            row.first_child().and_downcast::<gtk::Box>(),
            row.last_child().and_downcast::<gtk::Label>(),
        ) else {
            return;
        };
        let Some(picture) = frame.first_child().and_downcast::<gtk::Picture>() else {
            return;
        };
        let labels = self.view.upgrade().and_then(|v| v.page_labels());
        let label = labels.and_then(|labels| labels.get(page).cloned());
        number.set_label(&label.unwrap_or_else(|| (page + 1).to_string()));
        frame.set_size_request(self.width.get(), self.frame_height(page));
        let texture = self.cache.borrow().get(page);
        picture.set_paintable(texture.as_ref());
        let mut bound = self.bound.borrow_mut();
        bound.retain(|slot| slot.item != *item);
        bound.push(Slot {
            item: item.clone(),
            frame,
            picture,
        });
        drop(bound);
        self.queue_update();
    }

    /// The row that shows page `page`, if there is one.
    fn slot_of(&self, page: usize) -> Option<(gtk::Box, gtk::Picture)> {
        self.bound
            .borrow()
            .iter()
            .find(|slot| slot.item.position() as usize == page)
            .map(|slot| (slot.frame.clone(), slot.picture.clone()))
    }

    /// A picture was drawn: keep it, and show it if its row is on show.
    fn arrived(&self, page: usize, texture: &gdk::Texture) {
        let ratio = f64::from(texture.height()) / f64::from(texture.width().max(1));
        // The side panel and the grid both hear of every picture; it was drawn in the size of
        // the one on show.
        if !self.scroller.is_mapped() {
            return;
        }
        // The enlarged page's sharp picture: it is larger than the grid's own.
        if let Some((wanted, _)) = self.peek_wish.get()
            && wanted == page
            && f64::from(texture.width()) > f64::from(self.width_in_pixels()) * 1.1
        {
            // Delivered, so the page view no longer has it on its list either.
            self.peek_wish.set(None);
            self.peek_asked.set(None);
            if let Some(peek) = self.peek.borrow().as_ref() {
                peek.sharp(page, texture);
            }
            return;
        }
        let moved = {
            let mut ratios = self.ratios.borrow_mut();
            let old = ratios.insert(page, ratio);
            old.is_none_or(|old| (old - ratio).abs() > 0.001)
        };
        self.cache.borrow_mut().insert(page, texture.clone());
        self.asked.borrow_mut().retain(|&p| p != page);
        self.outdated.borrow_mut().remove(&page);
        if let Some((frame, picture)) = self.slot_of(page) {
            if moved {
                frame.set_size_request(self.width.get(), self.frame_height(page));
            }
            picture.set_paintable(Some(texture));
        }
    }

    /// The pages whose rows are on show or near it.
    fn near_pages(&self) -> HashSet<usize> {
        let height = f64::from(self.scroller.height());
        self.bound
            .borrow()
            .iter()
            .filter(|slot| {
                slot.frame.compute_bounds(&self.scroller).is_some_and(|b| {
                    let top = f64::from(b.y());
                    near_view(top, top + f64::from(b.height()), height)
                })
            })
            .map(|slot| slot.item.position() as usize)
            .collect()
    }

    pub fn queue_update(&self) {
        if self.queued.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::timeout_add_local_once(PAUSE, move || {
            if let Some(pages) = me.upgrade() {
                pages.queued.set(false);
                pages.update();
            }
        });
    }

    /// Asks the page view for the pictures that are near the view and not kept yet.
    fn update(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        if !self.scroller.is_mapped() || self.scroller.height() == 0 {
            return;
        }
        let near = self.near_pages();
        // Rows that were just made have no place in the list yet: look again soon.
        if near.is_empty() && !self.bound.borrow().is_empty() {
            if self.retries.get() < RETRIES {
                self.retries.set(self.retries.get() + 1);
                self.queue_update();
            }
            return;
        }
        self.retries.set(0);
        let mut missing: Vec<usize> = {
            let mut cache = self.cache.borrow_mut();
            cache.trim(&near);
            let outdated = self.outdated.borrow();
            near.iter()
                .copied()
                .filter(|&p| cache.get(p).is_none() || outdated.contains(&p))
                .collect()
        };
        missing.sort_unstable();
        let peek = self.peek_wish.get();
        if *self.asked.borrow() != missing || self.peek_asked.get() != peek {
            match peek {
                // The enlarged page first: it is what is looked at.
                Some(wish) => {
                    let width = self.width_in_pixels();
                    let sized: Vec<(usize, i32)> = std::iter::once(wish)
                        .chain(missing.iter().map(|&p| (p, width)))
                        .collect();
                    view.request_thumbnails_sized(&sized);
                }
                None => view.request_thumbnails(&missing, self.width_in_pixels()),
            }
            self.asked.replace(missing);
            self.peek_asked.set(peek);
        }
    }

    /// Lets a page be dragged to another place, and be dropped on. The pages dragged are the
    /// selected ones if this page is one of them, else just this page. A line shows where the
    /// pages would go: beside the page in the grid, above or below it in the side panel.
    fn allow_dragging(
        me: &std::rc::Weak<Pages>,
        cell: &gtk::Overlay,
        frame: &gtk::Box,
        item: &gtk::ListItem,
    ) {
        let source = gtk::DragSource::builder()
            .actions(gdk::DragAction::MOVE)
            .build();
        let (weak, owner) = (item.downgrade(), me.clone());
        source.connect_prepare(move |_, _, _| {
            let (item, pages) = (weak.upgrade()?, owner.upgrade()?);
            let at = item.position() as usize;
            let mut dragged = pages.selected();
            if !dragged.contains(&at) {
                dragged = vec![at];
                pages.select(&dragged);
            }
            let text: Vec<String> = dragged.iter().map(usize::to_string).collect();
            Some(gdk::ContentProvider::for_value(&text.join(",").to_value()))
        });
        let picture_frame = frame.clone();
        let owner = me.clone();
        source.connect_drag_begin(move |source, _| {
            let paintable = gtk::WidgetPaintable::new(Some(&picture_frame));
            source.set_icon(Some(&paintable), 0, 0);
            if let Some(pages) = owner.upgrade() {
                pages.dragging.set(true);
                pages.close_peek(true);
            }
        });
        // The end of the drag leaves the keyboard where it began: it goes to the pages dragged.
        let owner = me.clone();
        source.connect_drag_end(move |_, _, _| {
            if let Some(pages) = owner.upgrade() {
                pages.dragging.set(false);
            }
            let owner = owner.clone();
            glib::idle_add_local_once(move || {
                if let Some(pages) = owner.upgrade()
                    && pages.list.is_grid()
                    && let Some(&first) = pages.selected().first()
                {
                    pages.list.scroll_to(first as u32);
                }
            });
        });
        cell.add_controller(source);

        // In the side panel a click without Ctrl or Shift also goes to the page. (The list
        // itself selects, and would select on hover too if it activated on a single click.)
        let click = gtk::GestureClick::new();
        let (weak, owner) = (item.downgrade(), me.clone());
        click.connect_released(move |gesture, presses, _, _| {
            let held = gesture.current_event_state();
            if presses == 1
                && !held.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
                && let (Some(item), Some(pages)) = (weak.upgrade(), owner.upgrade())
                && !pages.list.is_grid()
                && let Some(view) = pages.view.upgrade()
            {
                view.go_to_page(item.position() as usize);
            }
        });
        cell.add_controller(click);

        // The line: whether it is after the page, while something is dragged over it.
        let place: Rc<Cell<Option<bool>>> = Rc::default();
        let line = gtk::DrawingArea::builder().can_target(false).build();
        let (drawn, owner) = (place.clone(), me.clone());
        line.set_draw_func(move |_, cr, width, height| {
            let (Some(after), Some(pages)) = (drawn.get(), owner.upgrade()) else {
                return;
            };
            let (w, h) = (f64::from(width), f64::from(height));
            let thick = 3.0;
            let accent = crate::ACCENT;
            cr.set_source_rgb(
                f64::from(accent.red()),
                f64::from(accent.green()),
                f64::from(accent.blue()),
            );
            if pages.list.is_grid() {
                cr.rectangle(if after { w - thick } else { 0.0 }, 0.0, thick, h);
            } else {
                cr.rectangle(0.0, if after { h - thick } else { 0.0 }, w, thick);
            }
            let _ = cr.fill();
        });
        cell.add_overlay(&line);
        let show = move |at: Option<bool>| {
            if place.replace(at) != at {
                line.queue_draw();
            }
        };

        let target = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let after = {
            let (owner, cell) = (me.clone(), cell.downgrade());
            move |x: f64, y: f64| {
                let (Some(pages), Some(cell)) = (owner.upgrade(), cell.upgrade()) else {
                    return false;
                };
                if pages.list.is_grid() {
                    x > f64::from(cell.width()) / 2.0
                } else {
                    y > f64::from(cell.height()) / 2.0
                }
            }
        };
        let (look, side) = (show.clone(), after.clone());
        target.connect_motion(move |_, x, y| {
            look(Some(side(x, y)));
            gdk::DragAction::MOVE
        });
        let look = show.clone();
        target.connect_leave(move |_| look(None));
        let (weak, owner) = (item.downgrade(), me.clone());
        target.connect_drop(move |_, value, x, y| {
            show(None);
            let (Some(item), Some(pages), Ok(text)) =
                (weak.upgrade(), owner.upgrade(), value.get::<String>())
            else {
                return false;
            };
            let dragged: Vec<usize> = text.split(',').filter_map(|p| p.parse().ok()).collect();
            let to = pagemap::drop_place(&dragged, item.position() as usize, after(x, y));
            let Some(view) = pages.view.upgrade() else {
                return false;
            };
            let map = PageMap::move_to(view.page_count(), &dragged, to);
            if view.move_pages_to(&dragged, to) {
                // The dragged pages stay selected at their new place.
                let now: Vec<usize> = dragged.iter().filter_map(|&p| map.position_of(p)).collect();
                pages.select(&now);
            }
            true
        });
        cell.add_controller(target);
    }

    /// Lets the page grow into the enlarged page when the pointer rests on its picture (only
    /// once `enable_peek` was called: the grid, not the side panel). The enlarged page takes
    /// no input, so the pointer stays on this thumbnail while it is open, and leaving the
    /// thumbnail closes it.
    fn allow_peeking(me: &std::rc::Weak<Pages>, frame: &gtk::Box, item: &gtk::ListItem) {
        let motion = gtk::EventControllerMotion::new();
        let (weak, owner) = (item.downgrade(), me.clone());
        motion.connect_enter(move |_, _, _| {
            if let (Some(item), Some(pages)) = (weak.upgrade(), owner.upgrade()) {
                pages.peek_later(&item);
            }
        });
        let owner = me.clone();
        motion.connect_leave(move |_| {
            if let Some(pages) = owner.upgrade() {
                pages.close_peek(true);
            }
        });
        frame.add_controller(motion);
    }

    /// Gives the grid an enlarged page for the page the pointer rests on. Gives the layer that
    /// shows it, to be put in an overlay above `widget()`. Any click, scroll or key closes it,
    /// and so does the grid going out of sight.
    pub fn enable_peek(&self) -> gtk::Widget {
        let peek = Peek::new();
        let layer = peek.widget().clone();
        self.peek.replace(Some(peek));
        // Each of these lets the event go on to the grid.
        let press = gtk::GestureClick::new();
        press.set_button(0);
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        press.connect_pressed(move |_, _, _, _| {
            if let Some(pages) = me.upgrade() {
                pages.close_peek(true);
            }
        });
        self.scroller.add_controller(press);
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        wheel.connect_scroll(move |_, _, _| {
            if let Some(pages) = me.upgrade() {
                pages.close_peek(true);
            }
            glib::Propagation::Proceed
        });
        self.scroller.add_controller(wheel);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        keys.connect_key_pressed(move |_, _, _, _| {
            if let Some(pages) = me.upgrade() {
                pages.close_peek(true);
            }
            glib::Propagation::Proceed
        });
        self.scroller.add_controller(keys);
        // Scrolled by other means (the scroll bar, the keyboard, a page put into view).
        let me = self.me.clone();
        self.scroller.vadjustment().connect_value_changed(move |_| {
            if let Some(pages) = me.upgrade() {
                pages.close_peek(true);
            }
        });
        let me = self.me.clone();
        self.scroller.connect_unmap(move |_| {
            if let Some(pages) = me.upgrade() {
                pages.close_peek(false);
            }
        });
        layer
    }

    /// The pointer came onto a page's picture: after a short wait, if it is still there, the
    /// page grows, so that sweeping across the grid does not pop pages.
    fn peek_later(&self, item: &gtk::ListItem) {
        if self.peek.borrow().is_none() || self.dragging.get() {
            return;
        }
        let me = self.me.clone();
        let item = item.downgrade();
        let source = glib::timeout_add_local_once(peek::HOVER_DELAY, move || {
            if let Some(pages) = me.upgrade() {
                pages.peek_timer.take();
                if let Some(item) = item.upgrade() {
                    pages.open_peek(&item);
                }
            }
        });
        if let Some(old) = self.peek_timer.replace(Some(source)) {
            old.remove();
        }
    }

    /// Grows the page of `item` from its thumbnail, and asks for its sharp picture.
    fn open_peek(&self, item: &gtk::ListItem) {
        let Some(peek) = self.peek.borrow().clone() else {
            return;
        };
        if self.dragging.get() || !self.scroller.is_mapped() {
            return;
        }
        let page = item.position() as usize;
        let Some((frame, _)) = self.slot_of(page) else {
            return;
        };
        let Some(bounds) = frame.compute_bounds(peek.widget()) else {
            return;
        };
        let thumb = Rect::new(
            f64::from(bounds.x()),
            f64::from(bounds.y()),
            f64::from(bounds.width()),
            f64::from(bounds.height()),
        );
        let small = self.cache.borrow().get(page);
        let Some(width) = peek.show(page, thumb, small.as_ref()) else {
            return;
        };
        let pixels = (width * f64::from(self.scroller.scale_factor())).round() as i32;
        self.peek_wish.set(Some((page, pixels)));
        self.update();
    }

    /// The enlarged page closes (folding back into its thumbnail if `animated`), and a page
    /// about to grow does not.
    fn close_peek(&self, animated: bool) {
        if let Some(old) = self.peek_timer.take() {
            old.remove();
        }
        if let Some(peek) = self.peek.borrow().as_ref() {
            if animated {
                peek.hide();
            } else {
                peek.hide_now();
            }
        }
        // Its sharp picture is no longer wanted.
        if self.peek_wish.take().is_some() {
            self.queue_update();
        }
    }

    /// The selected pages, in order.
    pub fn selected(&self) -> Vec<usize> {
        let set = self.selection.selection();
        (0..set.size())
            .map(|i| set.nth(i as u32) as usize)
            .collect()
    }

    /// Gives the pages the keyboard.
    pub fn focus(&self) {
        self.list.widget().grab_focus();
    }

    /// Selects page `page`, scrolls to it and gives it the keyboard.
    pub fn start_at(&self, page: usize) {
        self.mark(&[page]);
        self.selection_changed();
        if page < self.model.n_items() as usize
            && let Rows::Grid(grid) = &self.list
        {
            grid.scroll_to(page as u32, gtk::ListScrollFlags::FOCUS, None);
            grid.grab_focus();
        }
    }

    /// Selects exactly these pages (the rows that exist), and puts the first into view.
    pub fn select(&self, pages: &[usize]) {
        self.mark(pages);
        let count = self.model.n_items() as usize;
        if let Some(&first) = pages.iter().find(|&&p| p < count)
            && self.scroller.is_mapped()
        {
            self.list.scroll_to(first as u32);
        }
        self.selection_changed();
    }

    /// The selection changed, which the page tools' buttons depend on.
    fn selection_changed(&self) {
        if let Some(f) = self.on_selection.borrow().as_ref() {
            f();
        }
    }

    /// Marks the page being read, unless several pages are selected. Gives the page, if the
    /// list has a row for it and was marked.
    fn mark_current(&self) -> Option<u32> {
        if self.list.is_grid() {
            return None;
        }
        let page = self.view.upgrade()?.current_page();
        if page >= self.selection.n_items() as usize {
            return None;
        }
        let selected = self.selected();
        if selected.len() > 1 {
            return None;
        }
        let page = page as u32;
        if selected != [page as usize] {
            self.syncing.set(true);
            self.selection.select_item(page, true);
            self.syncing.set(false);
            self.selection_changed();
        }
        Some(page)
    }

    /// Marks the page being read and scrolls its row into view.
    pub fn show_current(&self) {
        if let Some(page) = self.mark_current()
            && self.scroller.is_mapped()
        {
            self.list.scroll_to(page);
        }
    }

    /// Pages were deleted, moved or added: the pictures and heights go with their pages and
    /// the list has a row for each page now.
    pub fn remap(&self, map: &PageMap) {
        self.close_peek(false);
        self.cache.borrow_mut().remap(map);
        for set in [&self.changed, &self.outdated] {
            let old = std::mem::take(&mut *set.borrow_mut());
            set.borrow_mut()
                .extend(old.into_iter().filter_map(|p| map.position_of(p)));
        }
        {
            let mut ratios = self.ratios.borrow_mut();
            let old = std::mem::take(&mut *ratios);
            ratios.extend(
                old.into_iter()
                    .filter_map(|(p, r)| map.position_of(p).map(|n| (n, r))),
            );
        }
        self.asked.borrow_mut().clear();
        // In the grid the selected pages stay selected wherever they went; pages that came
        // back (an undone deletion) are selected instead: the page after the one put back
        // was selected, the one that had taken its place.
        let fresh: Vec<usize> = (0..map.new_count())
            .filter(|&p| map.origin(p).is_none())
            .collect();
        let kept: Vec<usize> = if !self.list.is_grid() {
            Vec::new()
        } else if !fresh.is_empty() && fresh.len() < map.new_count() {
            fresh
        } else {
            self.selected()
                .into_iter()
                .filter_map(|p| map.position_of(p))
                .collect()
        };
        self.set_rows(map.new_count());
        self.mark(&kept);
        if let Some(&first) = kept.first()
            && self.scroller.is_mapped()
        {
            self.list.scroll_to(first as u32);
        }
        self.selection_changed();
        self.show_current();
        self.queue_update();
    }

    /// Gives the list a row for each page. The rows that stay keep their place on screen; what
    /// they show is set again, for other pages may be in their places now.
    fn set_rows(&self, count: usize) {
        let old = self.model.n_items() as usize;
        let same = old.min(count);
        let more: Vec<String> = (same + 1..=count).map(|n| n.to_string()).collect();
        let more: Vec<&str> = more.iter().map(String::as_str).collect();
        self.syncing.set(true);
        self.model
            .splice(same as u32, (old - same) as u32, more.as_slice());
        self.syncing.set(false);
        let rows: Vec<gtk::ListItem> = self.bound.borrow().iter().map(|s| s.item.clone()).collect();
        for item in &rows {
            self.bind(item);
        }
    }

    /// Selects exactly these pages, without telling anybody.
    fn mark(&self, pages: &[usize]) {
        let count = self.model.n_items();
        let set = gtk::Bitset::new_empty();
        for &p in pages.iter().filter(|&&p| p < count as usize) {
            set.add(p as u32);
        }
        self.syncing.set(true);
        self.selection
            .set_selection(&set, &gtk::Bitset::new_range(0, count));
        self.syncing.set(false);
    }

    /// Makes the grid's thumbnails one step larger or smaller. Gives whether it could.
    pub fn zoom(&self, larger: bool) -> bool {
        let Some(width) = next_width(self.width.get(), larger) else {
            return false;
        };
        self.width.set(width);
        // The thumbnail the enlarged page came from changes its size and place at once.
        self.close_peek(false);
        // What is on show stays while the pictures are drawn again in the new size.
        let kept: Vec<usize> = (0..self.model.n_items() as usize)
            .filter(|&p| self.cache.borrow().get(p).is_some())
            .collect();
        self.outdated.borrow_mut().extend(kept);
        self.asked.borrow_mut().clear();
        for slot in self.bound.borrow().iter() {
            let page = slot.item.position() as usize;
            slot.frame.set_size_request(width, self.frame_height(page));
        }
        self.queue_update();
        true
    }

    /// Whether the thumbnails can get smaller, and larger.
    pub fn can_zoom(&self) -> (bool, bool) {
        let width = self.width.get();
        (
            next_width(width, false).is_some(),
            next_width(width, true).is_some(),
        )
    }

    /// Calls `f` with a page that was opened: double-clicked, or Enter pressed on it.
    pub fn connect_open(&self, f: impl Fn(usize) + 'static) {
        self.on_open.replace(Some(Box::new(f)));
    }

    /// Calls `f` when other pages are selected.
    pub fn connect_selection_changed(&self, f: impl Fn() + 'static) {
        self.on_selection.replace(Some(Box::new(f)));
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroller
    }

    fn window(&self) -> Option<gtk::Window> {
        self.scroller.root().and_downcast::<gtk::Window>()
    }

    /// The Delete key deletes the selected pages.
    fn connect_keys(&self) {
        let keys = gtk::EventControllerKey::new();
        let me = self.me.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            let plain = !mods.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::ALT_MASK,
            );
            if plain
                && matches!(key, gdk::Key::Delete | gdk::Key::KP_Delete)
                && let Some(pages) = me.upgrade()
            {
                pages.delete();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.list.widget().add_controller(keys);
    }

    pub fn add_blank(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let after = self
            .selected()
            .last()
            .copied()
            .unwrap_or_else(|| view.current_page());
        if let Some(new) = view.insert_blank_after(after) {
            self.select(&[new]);
            // The pages show the new page too: they stayed on the page it came after.
            view.go_to_page(new);
        }
    }

    pub fn insert_pdf(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let at = self
            .selected()
            .last()
            .map_or(view.page_count(), |&last| last + 1);
        self.pick_pdf("Insert Pages from a PDF", move |pages, path| {
            let Some(view) = pages.view.upgrade() else {
                return;
            };
            if let Some(added) = view.insert_pdf(&path, at) {
                pages.select(&(at..at + added).collect::<Vec<_>>());
            }
        });
    }

    /// Asks for a PDF file and gives its path to `done`.
    fn pick_pdf(&self, title: &str, done: impl FnOnce(Rc<Self>, PathBuf) + 'static) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF"));
        filter.add_mime_type("application/pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(title)
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let me = self.me.clone();
        dialog.open(
            self.window().as_ref(),
            None::<&gio::Cancellable>,
            move |result| {
                let (Ok(file), Some(pages)) = (result, me.upgrade()) else {
                    return;
                };
                if let Some(path) = file.path() {
                    done(pages, path);
                }
            },
        );
    }

    /// Reverses the order of the selected pages, or of all when fewer than two are selected.
    pub fn reverse(&self) {
        if let Some(view) = self.view.upgrade() {
            view.reverse_pages(&self.selected());
        }
    }

    /// Lets the two selected pages trade places.
    pub fn swap(&self) {
        if let Some(view) = self.view.upgrade() {
            view.swap_pages(&self.selected());
        }
    }

    /// Asks for a second PDF, and how its pages are ordered, and weaves them in.
    pub fn interleave(&self) {
        self.pick_pdf("Interleave with a PDF", |pages, path| {
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let reversed = gtk::CheckButton::with_label("Second file is in reverse order");
            let body = format!(
                "The pages of “{name}” are put in between: one page of this document, one of \
                 that file, and so on."
            );
            let dialog = adw::AlertDialog::new(Some("Interleave Pages"), Some(&body));
            dialog.set_extra_child(Some(&reversed));
            dialog.add_responses(&[("cancel", "Cancel"), ("interleave", "Interleave")]);
            dialog.set_response_appearance("interleave", adw::ResponseAppearance::Suggested);
            dialog.set_default_response(Some("interleave"));
            dialog.set_close_response("cancel");
            let me = pages.me.clone();
            dialog.connect_response(Some("interleave"), move |_, _| {
                if let Some(pages) = me.upgrade() {
                    pages.interleave_with(&path, reversed.is_active());
                }
            });
            dialog.present(pages.window().as_ref());
        });
    }

    pub fn interleave_with(&self, path: &Path, reverse_second: bool) {
        if let Some(view) = self.view.upgrade() {
            view.interleave_pdf(path, reverse_second);
        }
    }

    /// Asks for a PDF whose first pages take the place of the selected ones.
    pub fn replace(&self) {
        if self.selected().is_empty() {
            return;
        }
        self.pick_pdf("Replace Pages with Those of a PDF", |pages, path| {
            pages.replace_with(&path);
        });
    }

    pub fn replace_with(&self, path: &Path) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        if view.replace_pages(&selected, path) {
            // The new pages are drawn at once, not after a pause as while typing.
            self.outdated.borrow_mut().extend(selected);
            self.update();
        }
    }

    /// Asks how many pages each file gets, and for the folder, and writes the files.
    pub fn split_files(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let row = adw::SpinRow::with_range(1.0, view.page_count().max(1) as f64, 1.0);
        row.set_title("Pages in each file");
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&row);
        let dialog = adw::AlertDialog::new(
            Some("Split into Files"),
            Some(
                "The pages are written in order into new PDF files. This document stays as it is.",
            ),
        );
        dialog.set_extra_child(Some(&list));
        dialog.add_responses(&[("cancel", "Cancel"), ("folder", "Choose Folder…")]);
        dialog.set_response_appearance("folder", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("folder"));
        dialog.set_close_response("cancel");
        let me = self.me.clone();
        dialog.connect_response(Some("folder"), move |_, _| {
            let Some(pages) = me.upgrade() else {
                return;
            };
            // A number still being typed counts.
            row.update();
            let per_file = row.value() as usize;
            let chooser = gtk::FileDialog::builder()
                .title("Folder for the Files")
                .modal(true)
                .build();
            let me = me.clone();
            chooser.select_folder(
                pages.window().as_ref(),
                None::<&gio::Cancellable>,
                move |result| {
                    let (Ok(folder), Some(pages)) = (result, me.upgrade()) else {
                        return;
                    };
                    if let Some(folder) = folder.path() {
                        pages.split_into(per_file, &folder);
                    }
                },
            );
        });
        dialog.present(self.window().as_ref());
    }

    pub fn split_into(&self, per_file: usize, folder: &Path) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        if let Some(written) = view.split_into_files(per_file, folder) {
            let name = folder.file_name().map_or_else(
                || folder.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let files = if written == 1 { "file" } else { "files" };
            view.notify(&format!("Saved {written} {files} in {name}"));
        }
    }

    /// The pages a page setup tool acts on: the selected ones, or all when none is.
    fn selected_or_all(&self) -> Vec<usize> {
        let selected = self.selected();
        match self.view.upgrade() {
            Some(view) if selected.is_empty() => (0..view.page_count()).collect(),
            _ => selected,
        }
    }

    /// Asks for a page size and gives it to the pages.
    pub fn page_size(&self) {
        let pages = self.selected_or_all();
        let me = self.me.clone();
        let count = pages.len();
        pagesetup::ask_size(self.window().as_ref(), count, move |size, scale| {
            if let Some(me) = me.upgrade() {
                me.resize(&pages, size, scale);
            }
        });
    }

    fn resize(&self, pages: &[usize], (width, height): (f64, f64), scale: bool) {
        if let Some(view) = self.view.upgrade()
            && view.resize_pages(pages, width, height, scale)
        {
            self.redraw(pages);
        }
    }

    /// Asks for margins and cuts them off the pages, or takes their crop away.
    pub fn crop(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let pages = self.selected_or_all();
        let me = self.me.clone();
        let cropped = view.any_cropped(&pages);
        let count = pages.len();
        pagesetup::ask_crop(self.window().as_ref(), count, cropped, move |margins| {
            if let Some(me) = me.upgrade() {
                me.crop_with(&pages, margins);
            }
        });
    }

    fn crop_with(&self, pages: &[usize], margins: Option<[f64; 4]>) {
        if let Some(view) = self.view.upgrade()
            && view.crop_pages(pages, margins)
        {
            self.redraw(pages);
        }
    }

    /// Asks how the pages are numbered, and numbers them.
    pub fn number(&self) {
        let pages = self.selected_or_all();
        let me = self.me.clone();
        let count = pages.len();
        pagesetup::ask_labels(
            self.window().as_ref(),
            count,
            move |style, prefix, first| {
                if let Some(view) = me.upgrade().and_then(|me| me.view.upgrade()) {
                    view.number_pages(&pages, style, prefix, first);
                }
            },
        );
    }

    /// Asks for a header and footer, and puts them on the pages or takes them away.
    pub fn header_footer(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        let me = self.me.clone();
        headfoot::ask(
            self.window().as_ref(),
            selected.len(),
            !view.headed_pages().is_empty(),
            move |answer, only_selected| {
                if let Some(me) = me.upgrade() {
                    me.header_footer_with(only_selected.then_some(&selected), &answer);
                }
            },
        );
    }

    fn header_footer_with(&self, selected: Option<&Vec<usize>>, answer: &Answer) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let pages = selected.map_or_else(|| (0..view.page_count()).collect(), Vec::clone);
        let changed = match answer {
            Answer::Add(asked) => view.add_header_footer(&pages, asked),
            Answer::Remove => view.remove_header_footer(&pages),
        };
        self.redraw(&changed);
    }

    /// Draws these pages' pictures again at once, not after a pause as while typing.
    fn redraw(&self, pages: &[usize]) {
        self.outdated.borrow_mut().extend(pages);
        self.update();
    }

    /// A step of a drive script (see `pages/drive.rs`): what the menu does, without asking.
    pub fn drive(&self, step: &OrganizeStep) {
        match step {
            OrganizeStep::Select(pages) => {
                self.select(pages);
                self.selection_changed();
            }
            OrganizeStep::Reverse => self.reverse(),
            OrganizeStep::Swap => self.swap(),
            OrganizeStep::Interleave(path, reverse) => self.interleave_with(path, *reverse),
            OrganizeStep::Replace(path) => self.replace_with(path),
            OrganizeStep::Split(per_file, folder) => self.split_into(*per_file, folder),
            OrganizeStep::PageSize(width, height, scale) => {
                let size = (pagesetup::points(*width), pagesetup::points(*height));
                self.resize(&self.selected_or_all(), size, *scale);
            }
            OrganizeStep::Crop(margins) => {
                let margins = margins.map(|m| m.map(pagesetup::points));
                self.crop_with(&self.selected_or_all(), margins);
            }
            OrganizeStep::HeadFoot(words) => {
                let answer = match words.as_str() {
                    "off" => Answer::Remove,
                    words => Answer::Add(HeadFoot::from_script(words)),
                };
                self.header_footer_with(Some(&self.selected_or_all()), &answer);
            }
            OrganizeStep::Labels(style, first, prefix) => {
                if let Some(view) = self.view.upgrade() {
                    view.number_pages(&self.selected_or_all(), *style, prefix, *first);
                }
            }
        }
    }

    pub fn shift(&self, up: bool) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        let (map, _) = PageMap::shift(view.page_count(), &selected, up);
        if view.shift_pages(&selected, up) {
            let now: Vec<usize> = selected
                .iter()
                .filter_map(|&p| map.position_of(p))
                .collect();
            self.select(&now);
        }
    }

    /// Turns the selected pages clockwise by `degrees`.
    pub fn rotate(&self, degrees: i64) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        if view.rotate_pages(&selected, degrees) {
            // The turned pages are drawn again at once, not after a pause as while typing.
            self.outdated.borrow_mut().extend(selected);
            self.update();
        }
    }

    /// Copies the selected pages to right after the last of them; the copies are selected.
    pub fn duplicate(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        if let Some(at) = view.duplicate_pages(&selected) {
            self.select(&(at..at + selected.len()).collect::<Vec<_>>());
        }
    }

    pub fn delete(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let selected = self.selected();
        if view.delete_pages(&selected) {
            // The page that took the place of the first one deleted.
            let first = selected.first().copied().unwrap_or(0);
            self.select(&[first.min(view.page_count().saturating_sub(1))]);
        }
    }

    pub fn split(&self) {
        let selected = self.selected();
        if selected.is_empty() {
            return;
        }
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF"));
        filter.add_mime_type("application/pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Save Selected Pages")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .initial_name("Selected pages.pdf")
            .build();
        let me = self.me.clone();
        dialog.save(
            self.window().as_ref(),
            None::<&gio::Cancellable>,
            move |result| {
                let (Ok(file), Some(pages)) = (result, me.upgrade()) else {
                    return;
                };
                let (Some(mut path), Some(view)) = (file.path(), pages.view.upgrade()) else {
                    return;
                };
                if path.extension().is_none() {
                    path.set_extension("pdf");
                }
                if view.save_pages_as(&selected, &path) {
                    let name = path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    view.notify(&format!("Saved {} pages to {name}", selected.len()));
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_zooms_in_steps_and_stops_at_its_ends() {
        assert_eq!(next_width(THUMB_WIDTH, true), Some(200));
        assert_eq!(next_width(THUMB_WIDTH, false), Some(110));
        assert_eq!(next_width(WIDTHS[0], false), None);
        assert_eq!(next_width(WIDTHS[WIDTHS.len() - 1], true), None);
    }

    #[test]
    fn rows_near_the_view_get_pictures() {
        // A list 400 tall: rows up to half a window above and a window and a half down count.
        assert!(near_view(0.0, 100.0, 400.0));
        assert!(near_view(300.0, 500.0, 400.0));
        assert!(near_view(-250.0, -150.0, 400.0));
        assert!(near_view(550.0, 700.0, 400.0));
        assert!(!near_view(-400.0, -250.0, 400.0));
        assert!(!near_view(650.0, 800.0, 400.0));
    }

    #[test]
    fn the_cache_drops_the_oldest_pictures_but_not_wanted_ones() {
        let mut cache = Cache::new(3);
        for page in 0..5 {
            cache.insert(page, page * 10);
        }
        cache.trim(&HashSet::from([0]));
        // Over by two: page 0 is spared, so pages 1 and 2 go.
        assert_eq!(cache.get(0), Some(0));
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.get(2), None);
        assert_eq!(cache.get(3), Some(30));
        assert_eq!(cache.get(4), Some(40));
        cache.remove(3);
        assert_eq!(cache.get(3), None);
        cache.insert(4, 41);
        assert_eq!(cache.get(4), Some(41));
        cache.clear();
        assert_eq!(cache.get(0), None);
    }
    #[test]
    fn pictures_go_with_their_pages_when_pages_move() {
        let mut cache = Cache::new(10);
        for page in 0..4 {
            cache.insert(page, page * 10);
        }
        // Page 1 deleted: the pictures of 2 and 3 are now pages 1 and 2.
        cache.remap(&PageMap::delete(4, &[1]));
        assert_eq!(cache.get(0), Some(0));
        assert_eq!(cache.get(1), Some(20));
        assert_eq!(cache.get(2), Some(30));
        assert_eq!(cache.get(3), None);
        // A page added at the front pushes them down; the new page has no picture.
        cache.remap(&PageMap::insert(3, 0, 1));
        assert_eq!(cache.get(0), None);
        assert_eq!(cache.get(1), Some(0));
        assert_eq!(cache.get(3), Some(30));
    }
}
