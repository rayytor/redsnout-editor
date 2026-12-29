//! The library screen: a grid of covers under a header bar with Add, search and remove, and
//! a search bar that slides down under it.
//!
//! Every document is a card. Its cover is page 1, drawn by the engine one document at a time
//! on a background thread (see `cover.rs`) and shown when it arrives.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::batch;
use crate::cover::{self, Drawn, Failure};
use crate::lock;
use crate::preview::{self, Hooks, Preview};
use crate::props::{self, Passwords};
use crate::settings::{self, Collection, CoverChoice, Settings};
use crate::shelf;

/// The size of a cover on the screen, in pixels: A4 portrait.
const COVER_WIDTH: i32 = 180;
const COVER_HEIGHT: i32 = 254;
/// Covers are drawn at twice the width they are shown at, so they stay sharp.
/// The space between covers, in both directions.
const GRID_GAP: i32 = 12;
/// The most covers in a row.
const MOST_COLUMNS: i32 = 12;
/// How long the pointer rests on a cover before its preview opens.
const HOVER_DELAY: Duration = Duration::from_millis(350);
const COVER_PIXELS: u32 = 2 * COVER_WIDTH as u32;

/// A document whose cover is wanted: which page (`None`: only its title), and the password.
struct CoverJob {
    path: PathBuf,
    page: Option<usize>,
    password: Option<String>,
}

type CoverResult = (PathBuf, Result<Drawn, Failure>);

/// How many covers fit in a row of `width` pixels, and how wide each is: as many as fit at
/// the normal cover width (two at least, so a phone shows two in a row; one when there is
/// not even room for two small ones), widened so that the row is filled edge to edge.
fn cover_grid(width: i32) -> (i32, i32) {
    let columns = ((width + GRID_GAP) / (COVER_WIDTH + GRID_GAP)).clamp(2, MOST_COLUMNS);
    let covers = (width - (columns - 1) * GRID_GAP) / columns;
    if covers < COVER_WIDTH * 3 / 4 {
        (1, width.max(1))
    } else {
        (columns, covers)
    }
}

/// What a document is called in the library: its file name without `.pdf`.
pub fn display_name(path: &Path) -> String {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    match name.len().checked_sub(4) {
        Some(cut) if name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".pdf") => {
            name[..cut].to_string()
        }
        _ => name,
    }
}

/// Whether a file is taken into the library: its name ends in `.pdf`, in any letter case.
pub fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Whether a document called `name` stays visible while `query` is typed in the search box.
pub fn matches(name: &str, query: &str) -> bool {
    name.to_lowercase().contains(&query.to_lowercase())
}

/// Whether a document stays visible for `query`: the search looks at the name shown (the
/// PDF's title, or else the file name), the file name and the tags.
pub fn card_matches(shown: &str, file_name: &str, tags: &[String], query: &str) -> bool {
    matches(shown, query) || matches(file_name, query) || tags.iter().any(|t| matches(t, query))
}

/// "1 document", "5 documents".
pub fn documents(n: usize) -> String {
    if n == 1 {
        "1 document".to_string()
    } else {
        format!("{n} documents")
    }
}

/// The documents from `from` to `to` (both included, in either order) in `order`; nothing when
/// one of them is not in it.
fn range_between(order: &[PathBuf], from: &Path, to: &Path) -> Vec<PathBuf> {
    let (Some(a), Some(b)) = (
        order.iter().position(|p| p == from),
        order.iter().position(|p| p == to),
    ) else {
        return Vec::new();
    };
    order[a.min(b)..=a.max(b)].to_vec()
}

struct Card {
    path: PathBuf,
    /// The file name without `.pdf`.
    name: String,
    /// The title the PDF carries, once the engine has read it.
    title: RefCell<Option<String>>,
    /// The caption under the cover.
    caption: gtk::Label,
    /// The document asks for a password that has not been given.
    locked: Cell<bool>,
    /// False when the file was not there when the card was made.
    present: bool,
    button: gtk::Button,
    view: cover::View,
    /// The page it was left on, or that the file is missing.
    status: gtk::Label,
    /// The round mark on the cover in selection mode: empty, or ticked when picked.
    badge: gtk::Image,
    /// Picked in selection mode.
    picked: Cell<bool>,
    /// The size in points of the page the cover shows, once the engine has drawn it (the
    /// preview card needs the page's shape before its own page is drawn).
    page_size: Cell<Option<(f64, f64)>>,
    /// The size in points of every page of the document, once the engine has read it.
    page_sizes: RefCell<Vec<(f64, f64)>>,
    /// The whole page, when the page is wider than it is tall (the cover shows only its right
    /// half); the preview card unfolds the cover into it.
    whole_page: RefCell<Option<gdk::Texture>>,
}

pub struct Library {
    page: adw::NavigationPage,
    header: adw::HeaderBar,
    settings: Rc<RefCell<Settings>>,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    /// Holds the grid and, above it, the preview card.
    overlay: gtk::Overlay,
    preview: Rc<Preview>,
    passwords: Passwords,
    /// The wait before the pointer resting on a cover opens its preview.
    hover_timer: RefCell<Option<glib::SourceId>>,
    shelf: adw::WrapBox,
    grid: gtk::FlowBox,
    count: gtk::Label,
    search: gtk::SearchEntry,
    search_bar: gtk::SearchBar,
    /// The checkmark in the header: selection mode on or off.
    select: gtk::ToggleButton,
    /// "Collections > Name" and the way back, shown inside a collection.
    title: gtk::Label,
    back: gtk::Button,
    /// The folder tiles of the collections, with their heading.
    collections: gtk::Box,
    tiles: adw::WrapBox,
    toolbar: adw::ToolbarView,
    /// The bar at the bottom in selection mode.
    selected_label: gtk::Label,
    add_to: gtk::MenuButton,
    remove_from: gtk::Button,
    edit: gtk::Button,
    remove: gtk::Button,
    /// The collection that is open (its name), if any.
    current: RefCell<Option<String>>,
    /// The cover the last pick was made on, where a Shift+click range starts.
    anchor: RefCell<Option<PathBuf>>,
    /// The keys held when the cover was pressed.
    mods: Cell<gdk::ModifierType>,
    /// The documents a drag in progress carries.
    dragged: RefCell<Vec<PathBuf>>,
    dragging: Cell<bool>,
    /// The key handler is on the window.
    keys_added: Cell<bool>,
    busy: Rc<dyn Fn(&Path) -> bool>,
    cards: Rc<RefCell<Vec<Rc<Card>>>>,
    jobs: mpsc::Sender<CoverJob>,
    results: mpsc::Receiver<CoverResult>,
    /// Covers asked for and not yet delivered.
    pending: Cell<usize>,
    polling: Cell<bool>,
    /// How wide the covers are now.
    cover_width: Cell<i32>,
    /// A phone-sized window: the shelf's large card makes itself narrow.
    narrow: Cell<bool>,
    on_open: Rc<Open>,
    me: Weak<Library>,
}

/// Opens a document in the reader: from a preview card at the page given, with the card's
/// page flying into the reader; from anywhere else (`None`) at the page it was left on.
type Open = dyn Fn(&Path, Option<(usize, preview::Launch)>);

impl Library {
    /// `on_open` is called with the document to read when a card is clicked. A preview card
    /// also gives the page to open it at and its page picture, to fly into the reader; other
    /// cards give `None`, for the page it was left on. `busy` says
    /// whether the reader holds a document, so its file is not changed under it.
    pub fn new(
        settings: Rc<RefCell<Settings>>,
        passwords: Passwords,
        busy: impl Fn(&Path) -> bool + 'static,
        on_open: impl Fn(&Path, Option<(usize, preview::Launch)>) + 'static,
    ) -> Rc<Self> {
        let busy: Rc<dyn Fn(&Path) -> bool> = Rc::new(busy);
        let on_open: Rc<Open> = Rc::new(on_open);
        let (jobs, job_queue) = mpsc::channel::<CoverJob>();
        let (done, results) = mpsc::channel::<CoverResult>();
        std::thread::spawn(move || {
            for job in job_queue {
                let name = display_name(&job.path);
                let result = match std::fs::read(&job.path) {
                    Ok(bytes) => cover::draw(
                        &name,
                        bytes,
                        COVER_PIXELS,
                        job.page,
                        job.password.as_deref(),
                    ),
                    Err(e) => Err(Failure::Other(format!("{}: {e}", job.path.display()))),
                };
                if done.send((job.path, result)).is_err() {
                    break;
                }
            }
        });

        let grid = gtk::FlowBox::builder()
            .orientation(gtk::Orientation::Horizontal)
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(1)
            .max_children_per_line(12)
            .row_spacing(12)
            .column_spacing(12)
            .valign(gtk::Align::Start)
            // See the one style rule for this class in main.rs.
            .css_classes(["cover-grid"])
            .build();
        let holder = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        let shelf = adw::WrapBox::builder()
            .child_spacing(18)
            .line_spacing(12)
            .margin_bottom(24)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        let title = gtk::Label::builder()
            .label("Library")
            .css_classes(["title-3"])
            .build();
        // In the header bar, so it stays on screen when the collection is empty too.
        let back = gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text("Back to Library")
            .visible(false)
            .build();
        back.update_property(&[gtk::accessible::Property::Label("Back to Library")]);
        let collections = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_bottom(24)
            .visible(false)
            .build();
        let collections_title = gtk::Label::builder()
            .label("Collections")
            .xalign(0.0)
            .margin_bottom(12)
            .css_classes(["title-3"])
            .build();
        let tiles = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(12)
            .build();
        collections.append(&collections_title);
        collections.append(&tiles);
        let count = gtk::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();
        let heading = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_bottom(12)
            .build();
        heading.append(&title);
        heading.append(&count);
        heading.set_baseline_position(gtk::BaselinePosition::Center);
        title.set_valign(gtk::Align::Baseline);
        count.set_valign(gtk::Align::Baseline);
        holder.append(&shelf);
        holder.append(&collections);
        holder.append(&heading);
        holder.append(&grid);
        // The grid has a largest width, so rows never get too long.
        let clamp = adw::Clamp::builder()
            .maximum_size(1100)
            .tightening_threshold(900)
            .child(&holder)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("folder-documents-symbolic")
            .title("No Documents")
            .description(
                "Start a new document with the New Document button, add PDFs with the Add \
                 PDF button, or drop them here",
            )
            .build();
        let no_match = adw::StatusPage::builder()
            .icon_name("edit-find-symbolic")
            .title("No Results Found")
            .description("Try a different search")
            .build();
        let empty_collection = adw::StatusPage::builder()
            .icon_name("folder-symbolic")
            .title("No Documents in This Collection")
            .description(
                "Go back, select documents and use Add to Collection, or drag them onto the \
                 collection.",
            )
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&scroller, Some("grid"));
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&no_match, Some("nomatch"));
        stack.add_named(&empty_collection, Some("emptycollection"));

        let search = gtk::SearchEntry::builder().hexpand(true).build();
        search.update_property(&[gtk::accessible::Property::Label("Search")]);
        let search_bar = gtk::SearchBar::builder()
            .child(
                &adw::Clamp::builder()
                    .maximum_size(400)
                    .child(&search)
                    .build(),
            )
            .build();
        search_bar.connect_entry(&search);
        let search_toggle = gtk::ToggleButton::builder()
            .icon_name("edit-find-symbolic")
            .tooltip_text("Search (Ctrl+F)")
            .build();
        search_toggle.update_property(&[gtk::accessible::Property::Label("Search")]);
        search_bar
            .bind_property("search-mode-enabled", &search_toggle, "active")
            .bidirectional()
            .sync_create()
            .build();
        let add = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("Add PDF (Ctrl+O)")
            .action_name("win.add")
            .build();
        add.update_property(&[gtk::accessible::Property::Label("Add PDF")]);
        // A click opens a blank page at once; another page size is in the arrow's menu.
        let setup = gio::Menu::new();
        setup.append(Some("Other Page Size…"), Some("win.new-doc-setup"));
        let new_doc = adw::SplitButton::builder()
            .icon_name("document-new-symbolic")
            .tooltip_text("New Document (Ctrl+N)")
            .dropdown_tooltip("Other Page Size")
            .action_name("win.new-doc")
            .menu_model(&setup)
            .build();
        new_doc
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label("New Document")]);
        let new_collection = gtk::Button::builder()
            .icon_name("folder-new-symbolic")
            .tooltip_text("New Collection")
            .build();
        new_collection.update_property(&[gtk::accessible::Property::Label("New Collection")]);
        // Selection mode: a click on a cover picks it instead of opening it.
        let select = gtk::ToggleButton::builder()
            .icon_name("redsnout-select-documents-symbolic")
            .tooltip_text("Select Documents")
            .build();
        select.update_property(&[gtk::accessible::Property::Label("Select Documents")]);

        let header = adw::HeaderBar::new();
        header.pack_start(&back);
        header.pack_start(&new_doc);
        header.pack_start(&add);
        header.pack_start(&new_collection);
        header.pack_end(&crate::mainmenu::button(false));
        header.pack_end(&select);
        header.pack_end(&search_toggle);

        // The bar at the bottom while documents are being picked.
        let selected_label = gtk::Label::builder().css_classes(["numeric"]).build();
        let icon_button = |icon: &str, tip: &str| {
            let b = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .build();
            b.update_property(&[gtk::accessible::Property::Label(tip)]);
            b
        };
        let add_to = gtk::MenuButton::builder()
            .icon_name("folder-symbolic")
            .tooltip_text("Add to Collection")
            .build();
        add_to.update_property(&[gtk::accessible::Property::Label("Add to Collection")]);
        let remove_from = icon_button("list-remove-symbolic", "Remove from Collection");
        let edit = icon_button("document-edit-symbolic", "Edit Properties");
        let remove = icon_button("user-trash-symbolic", "Remove from Library");
        let actions = gtk::ActionBar::new();
        actions.pack_start(&selected_label);
        actions.pack_end(&remove);
        actions.pack_end(&edit);
        actions.pack_end(&remove_from);
        actions.pack_end(&add_to);

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&stack));
        // The preview card opens a document like a click on its cover does, at the page it
        // shows if its pages were turned.
        let preview = Preview::new(
            {
                let on_open = on_open.clone();
                move |path, page, launch| on_open(path, Some((page, launch)))
            },
            settings.clone(),
            passwords.clone(),
        );
        overlay.add_overlay(preview.widget());
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&overlay));
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&search_bar);
        toolbar.add_bottom_bar(&actions);
        toolbar.set_reveal_bottom_bars(false);
        toolbar.set_content(Some(&toasts));
        // Typing anywhere in the library starts a search.
        search_bar.set_key_capture_widget(Some(&toolbar));
        let page = adw::NavigationPage::with_tag(&toolbar, "Redsnout Editor", "library");

        let cards: Rc<RefCell<Vec<Rc<Card>>>> = Rc::default();
        let library = Rc::new_cyclic(|me| Library {
            page,
            header,
            settings,
            toasts,
            stack,
            overlay,
            preview,
            passwords,
            hover_timer: RefCell::new(None),
            shelf,
            grid,
            count,
            search,
            search_bar,
            select,
            title,
            back,
            collections,
            tiles,
            toolbar: toolbar.clone(),
            selected_label,
            add_to,
            remove_from,
            edit,
            remove,
            current: RefCell::new(None),
            anchor: RefCell::new(None),
            mods: Cell::new(gdk::ModifierType::empty()),
            dragged: RefCell::new(Vec::new()),
            dragging: Cell::new(false),
            keys_added: Cell::new(false),
            busy: busy.clone(),
            cards,
            jobs,
            results,
            pending: Cell::new(0),
            polling: Cell::new(false),
            cover_width: Cell::new(COVER_WIDTH),
            narrow: Cell::new(false),
            on_open,
            me: me.clone(),
        });

        library.preview.set_hooks(Hooks {
            toast: {
                let me = library.me.clone();
                Box::new(move |text| {
                    if let Some(library) = me.upgrade() {
                        library.toast(text);
                    }
                })
            },
            busy: {
                let busy = busy.clone();
                Box::new(move |path| busy(path))
            },
            changed: {
                let me = library.me.clone();
                Box::new(move |path, title| {
                    if let Some(library) = me.upgrade() {
                        library.properties_changed(path, title);
                    }
                })
            },
            unlock: {
                let me = library.me.clone();
                Box::new(move |path| {
                    if let Some(library) = me.upgrade() {
                        library.unlock(path);
                    }
                })
            },
        });
        let me = library.me.clone();
        library.page.connect_hidden(move |_| {
            if let Some(library) = me.upgrade() {
                library.preview.hide_now();
            }
        });

        // Search: only the cards whose name contains the text stay.
        let me = library.me.clone();
        library.search.connect_search_changed(move |_| {
            if let Some(library) = me.upgrade() {
                library.apply_filter();
                library.show_shelf();
                library.update_stack();
            }
        });
        // The covers follow the width the grid is given, as the window is resized, while the
        // library is on screen: a tick callback makes GTK draw a frame 60 times a second, and
        // while a document is read that would hold every key's frame until the next tick.
        let me = library.me.clone();
        let ticking = Rc::new(Cell::new(false));
        library.grid.connect_map(move |grid| {
            if ticking.replace(true) {
                return;
            }
            let (me, ticking) = (me.clone(), ticking.clone());
            grid.add_tick_callback(move |grid, _| match me.upgrade() {
                Some(library) if grid.is_mapped() => {
                    library.fit_covers(grid.width());
                    glib::ControlFlow::Continue
                }
                _ => {
                    ticking.set(false);
                    glib::ControlFlow::Break
                }
            });
        });
        // Closing the search bar shows everything again.
        let me = library.me.clone();
        library
            .search_bar
            .connect_search_mode_enabled_notify(move |bar| {
                if let (false, Some(library)) = (bar.is_search_mode(), me.upgrade()) {
                    library.search.set_text("");
                }
            });

        library.wire(&new_collection);

        // Dropping PDFs anywhere on the library adds them.
        let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let me = library.me.clone();
        target.connect_drop(move |_, value, _, _| {
            let (Ok(list), Some(library)) = (value.get::<gdk::FileList>(), me.upgrade()) else {
                return false;
            };
            library.add(list.files().iter().filter_map(|f| f.path()));
            true
        });
        toolbar.add_controller(target);

        let documents = library.settings.borrow().documents().to_vec();
        for path in documents {
            library.insert_card(&path, -1);
        }
        library.refresh_collections();
        library.update_stack();
        library.refresh_shelf();
        library
    }

    pub fn header(&self) -> &adw::HeaderBar {
        &self.header
    }

    pub fn page(&self) -> &adw::NavigationPage {
        &self.page
    }

    /// Ctrl+F: shows the search bar with the keyboard in it.
    pub fn focus_search(&self) {
        self.search_bar.set_search_mode(true);
        self.search.grab_focus();
    }

    /// Builds the shelf again from what is remembered: the documents opened before, the most
    /// recent first, whose files are still there.
    pub fn refresh_shelf(&self) {
        let entries: Vec<shelf::Entry> = {
            let settings = self.settings.borrow();
            let cards = self.cards.borrow();
            settings
                .recent()
                .into_iter()
                .filter(|r| r.path.is_file())
                .take(shelf::SHELF_SIZE)
                .map(|r| shelf::Entry {
                    path: r.path.clone(),
                    name: cards
                        .iter()
                        .find(|c| c.path == r.path)
                        .map_or_else(|| display_name(&r.path), |c| c.shown()),
                    page: if r.pages > 0 {
                        (r.page + 1).min(r.pages)
                    } else {
                        r.page + 1
                    },
                    pages: r.pages,
                    cover: cards
                        .iter()
                        .find(|c| c.path == r.path)
                        .and_then(|c| c.view.paintable()),
                })
                .collect()
        };
        {
            let settings = self.settings.borrow();
            let recent = settings.recent();
            for card in self.cards.borrow().iter() {
                let reading = recent.iter().find(|r| r.path == card.path);
                card.show_reading(reading.map(|r| (r.page, r.pages)));
            }
        }
        let me = self.me.clone();
        let open: Rc<dyn Fn(&Path)> = Rc::new(move |path| {
            if let Some(library) = me.upgrade() {
                (library.on_open)(path, None);
            }
        });
        shelf::fill(&self.shelf, &entries, &open, self.narrow.get());
        self.show_shelf();
    }

    /// A phone-sized window (or back): the shelf's large card is built again to fit.
    pub fn set_narrow(&self, narrow: bool) {
        if self.narrow.replace(narrow) != narrow {
            self.refresh_shelf();
        }
    }

    /// The shelf and the collections show on the library's front page when nothing is typed
    /// in the search box (and the shelf has cards, there is a collection).
    fn show_shelf(&self) {
        let front = self.current.borrow().is_none() && self.search.text().is_empty();
        self.shelf
            .set_visible(front && self.shelf.first_child().is_some());
        self.collections
            .set_visible(front && self.tiles.first_child().is_some());
    }

    /// Draws a document's cover again, after the document was changed.
    pub fn redraw_cover(&self, path: &Path) {
        let card = self
            .cards
            .borrow()
            .iter()
            .find(|c| c.path == path && c.present)
            .cloned();
        if let Some(card) = card {
            self.queue_cover(&card);
        }
    }

    /// Draws the covers again of documents that were locked and whose password has been
    /// given since (in the reader, say).
    pub fn redraw_unlocked(&self) {
        let cards: Vec<Rc<Card>> = self
            .cards
            .borrow()
            .iter()
            .filter(|c| c.locked.get() && props::password_for(&self.passwords, &c.path).is_some())
            .cloned()
            .collect();
        for card in cards {
            self.queue_cover(&card);
        }
    }

    /// Asks the background thread for what the cover of `card` is to show: the page chosen
    /// for it, or (for a picture cover) the title only, the picture itself being loaded here.
    fn queue_cover(&self, card: &Card) {
        let choice = self.settings.borrow().cover(&card.path);
        let page = match &choice {
            CoverChoice::First => Some(0),
            CoverChoice::Page(n) => Some(*n),
            CoverChoice::Image(file) => match gdk::Texture::from_filename(file) {
                Ok(texture) => {
                    card.view.set(Some(texture.upcast_ref()));
                    None
                }
                Err(e) => {
                    eprintln!("redsnout-editor: cover picture {}: {e}", file.display());
                    Some(0)
                }
            },
        };
        self.pending.set(self.pending.get() + 1);
        let _ = self.jobs.send(CoverJob {
            path: card.path.clone(),
            page,
            password: props::password_for(&self.passwords, &card.path),
        });
        self.start_polling();
    }

    /// The properties of a document were saved: its caption, the search, the shelf and the
    /// cover follow. `title` is the title it has now.
    fn properties_changed(&self, path: &Path, title: Option<String>) {
        let card = self.cards.borrow().iter().find(|c| c.path == path).cloned();
        if let Some(card) = card {
            card.set_title(title);
            card.locked.set(false);
            self.queue_cover(&card);
        }
        self.preview.file_changed(path);
        self.refresh_collections();
        self.apply_filter();
        self.update_stack();
        self.refresh_shelf();
    }

    /// Asks for the password of a locked document; once it opens, its cover is drawn.
    fn unlock(&self, path: &Path) {
        let Ok(bytes) = std::fs::read(path) else {
            self.toast("Could not read the document");
            return;
        };
        let me = self.me.clone();
        let file = path.to_path_buf();
        lock::unlock(&self.page, &self.passwords, path, bytes, move |_, _| {
            if let Some(library) = me.upgrade() {
                library.redraw_cover(&file);
                library.preview.unlocked();
            }
        });
    }

    /// Shows a short notice at the bottom of the library.
    pub fn toast(&self, message: &str) {
        self.toasts.add_toast(adw::Toast::new(message));
    }

    /// Takes the PDFs among `paths` into the library, newest first. Ones already there and
    /// files that are not PDFs are left out.
    pub fn add(&self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut added = false;
        for path in paths.into_iter().filter(|p| is_pdf(p)) {
            let stored = {
                let mut settings = self.settings.borrow_mut();
                if !settings.add_document(&path) {
                    continue;
                }
                settings.documents()[0].clone()
            };
            self.insert_card(&stored, 0);
            added = true;
        }
        if added {
            self.apply_filter();
            self.update_stack();
            self.save_settings();
        }
    }

    /// The Add dialog: any number of PDFs.
    pub fn choose_files(&self, parent: &adw::ApplicationWindow) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF"));
        filter.add_mime_type("application/pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let me = self.me.clone();
        dialog.open_multiple(Some(parent), None::<&gio::Cancellable>, move |result| {
            if let (Ok(files), Some(library)) = (result, me.upgrade()) {
                library.add(files.iter::<gio::File>().flatten().filter_map(|f| f.path()));
            }
        });
    }

    fn save_settings(&self) {
        let result = self.settings.borrow().save();
        if let Err(e) = result {
            self.toast(&format!("Could not save the library: {e}"));
        }
    }

    /// Sizes the covers so that whole rows fill `width` pixels.
    fn fit_covers(&self, width: i32) {
        if width <= 0 {
            return;
        }
        let (columns, cover) = cover_grid(width);
        if cover == self.cover_width.replace(cover) {
            return;
        }
        self.grid.set_max_children_per_line(columns as u32);
        let size = Self::cover_size(cover);
        for card in self.cards.borrow().iter() {
            card.view.resize(size);
        }
    }

    /// The size of a cover `width` pixels wide.
    fn cover_size(width: i32) -> (i32, i32) {
        (width, width * COVER_HEIGHT / COVER_WIDTH)
    }

    /// The documents of the collection that is open (`None`: the whole library is shown).
    fn members(&self) -> Option<Vec<PathBuf>> {
        let name = self.current.borrow().clone()?;
        Some(self.settings.borrow().collection_documents(&name))
    }

    /// Whether the card stays visible for `query` (name, title, tags) among `members`.
    fn shown_for(&self, card: &Card, query: &str, members: &Option<Vec<PathBuf>>) -> bool {
        if members.as_ref().is_some_and(|m| !m.contains(&card.path)) {
            return false;
        }
        let tags = self.settings.borrow().tags(&card.path);
        card_matches(&card.shown(), &card.name, &tags, query)
    }

    /// Shows the cards whose name, title or tags contain what is typed in the search box
    /// (only those of the open collection, when one is open).
    fn apply_filter(&self) {
        let query = self.search.text();
        let members = self.members();
        for card in self.cards.borrow().iter() {
            if let Some(child) = card.button.parent() {
                child.set_visible(self.shown_for(card, &query, &members));
            }
        }
        self.selection_changed();
    }

    fn update_stack(&self) {
        let members = self.members();
        let total = self
            .cards
            .borrow()
            .iter()
            .filter(|c| members.as_ref().is_none_or(|m| m.contains(&c.path)))
            .count();
        let query = self.search.text();
        // While something is typed in the search box the header counts what the search shows.
        let counted = if query.is_empty() {
            total
        } else {
            self.cards
                .borrow()
                .iter()
                .filter(|c| self.shown_for(c, &query, &members))
                .count()
        };
        self.count.set_label(&documents(counted));
        let name = if self.cards.borrow().is_empty() {
            "empty"
        } else if total == 0 {
            "emptycollection"
        } else if !self
            .cards
            .borrow()
            .iter()
            .any(|c| self.shown_for(c, &query, &members))
        {
            "nomatch"
        } else {
            "grid"
        };
        self.stack.set_visible_child_name(name);
    }

    /// Makes the card for a document and puts it at `position` (-1 is the end); a present
    /// file gets its cover drawn.
    fn insert_card(&self, path: &Path, position: i32) {
        let card = Rc::new(Card::new(path));
        card.set_selecting(self.select.is_active());
        card.view.resize(Self::cover_size(self.cover_width.get()));
        let me = self.me.clone();
        let clicked = card.clone();
        card.button.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.clicked(&clicked);
            }
        });
        // Resting the pointer on a cover for a moment opens its preview.
        let motion = gtk::EventControllerMotion::new();
        let me = self.me.clone();
        let entered = card.clone();
        motion.connect_enter(move |_, _, _| {
            if let Some(library) = me.upgrade() {
                library.hover_started(&entered);
            }
        });
        let me = self.me.clone();
        motion.connect_leave(move |_| {
            if let Some(library) = me.upgrade() {
                library.cancel_hover();
            }
        });
        card.button.add_controller(motion);
        // Which keys were held when the cover was pressed: Ctrl and Shift pick instead of open.
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        press.connect_pressed(move |gesture, _, _, _| {
            if let Some(library) = me.upgrade() {
                library.mods.set(gesture.current_event_state());
            }
        });
        card.button.add_controller(press);
        // Dragging a cover (or all the picked ones) onto a collection.
        let source = gtk::DragSource::builder()
            .actions(gdk::DragAction::COPY)
            .build();
        let me = self.me.clone();
        let dragged = card.clone();
        source.connect_prepare(move |_, _, _| {
            me.upgrade()?.prepare_drag(&dragged);
            Some(gdk::ContentProvider::for_value(
                &"redsnout-editor-documents".to_value(),
            ))
        });
        let me = self.me.clone();
        let dragged = card.clone();
        source.connect_drag_begin(move |_, drag| {
            if let Some(library) = me.upgrade() {
                library.drag_began(&dragged, drag);
            }
        });
        let me = self.me.clone();
        source.connect_drag_end(move |_, _, _| {
            if let Some(library) = me.upgrade() {
                library.dragging.set(false);
                library.dragged.borrow_mut().clear();
            }
        });
        card.button.add_controller(source);
        // GTK keeps sending the wheel to the cover until the pointer moves, so while the
        // preview is open the cover hands it on instead of scrolling the grid.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.me.clone();
        wheel.connect_scroll(move |controller, _, dy| match me.upgrade() {
            Some(library) if library.preview.is_open() => {
                library
                    .preview
                    .wheel(dy, controller.unit() == gdk::ScrollUnit::Wheel);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        card.button.add_controller(wheel);
        {
            let mut cards = self.cards.borrow_mut();
            match usize::try_from(position) {
                Ok(i) => cards.insert(i, card.clone()),
                Err(_) => cards.push(card.clone()),
            }
        }
        self.grid.insert(&card.button, position);
        if let Some(child) = card.button.parent() {
            child.set_focusable(false);
        }
        if card.present {
            self.queue_cover(&card);
        }
    }

    /// The pointer came onto a cover: after a short wait, if it is still there, the preview
    /// opens, so that sweeping across the grid does not pop cards. Not while documents are
    /// being picked or dragged.
    fn hover_started(&self, card: &Rc<Card>) {
        if !card.present || self.select.is_active() || self.dragging.get() {
            return;
        }
        let me = self.me.clone();
        let card = card.clone();
        let source = glib::timeout_add_local_once(HOVER_DELAY, move || {
            if let Some(library) = me.upgrade() {
                library.hover_timer.take();
                library.open_preview(&card);
            }
        });
        if let Some(old) = self.hover_timer.replace(Some(source)) {
            old.remove();
        }
    }

    /// The wait before a preview opens is over (or the pointer left): no preview will open.
    fn cancel_hover(&self) {
        if let Some(old) = self.hover_timer.take() {
            old.remove();
        }
    }

    fn open_preview(&self, card: &Card) {
        if self.select.is_active() || self.dragging.get() || self.preview.is_open() {
            return;
        }
        let Some(bounds) = card.view.frame.compute_bounds(&self.overlay) else {
            return;
        };
        let cover = preview::Rect::new(
            f64::from(bounds.x()),
            f64::from(bounds.y()),
            f64::from(bounds.width()),
            f64::from(bounds.height()),
        );
        self.preview.show(
            &card.path,
            &card.shown(),
            cover,
            (
                f64::from(self.overlay.width()),
                f64::from(self.overlay.height()),
            ),
            card.art(self.settings.borrow().cover(&card.path)),
            (card.view.frame.upcast_ref(), card.button.upcast_ref()),
        );
    }

    fn clicked(&self, card: &Rc<Card>) {
        let held = self.mods.replace(gdk::ModifierType::empty());
        let shift = held.contains(gdk::ModifierType::SHIFT_MASK);
        let ctrl = held.contains(gdk::ModifierType::CONTROL_MASK);
        if self.select.is_active() || shift || ctrl {
            // Ctrl or Shift on a cover outside selection mode starts it.
            if !self.select.is_active() {
                self.select.set_active(true);
            }
            let anchor = self.anchor.borrow().clone();
            match anchor {
                Some(from) if shift => {
                    let order: Vec<PathBuf> =
                        self.shown_cards().iter().map(|c| c.path.clone()).collect();
                    for path in range_between(&order, &from, &card.path) {
                        if let Some(c) = self.cards.borrow().iter().find(|c| c.path == path) {
                            c.set_picked(true);
                        }
                    }
                }
                _ => card.set_picked(!card.picked.get()),
            }
            *self.anchor.borrow_mut() = Some(card.path.clone());
            self.selection_changed();
        } else if self.preview.click_through() {
            // The card over the covers was clicked.
        } else if card.present {
            (self.on_open)(&card.path, None);
        } else {
            self.missing_clicked(card);
        }
    }

    /// A click on the card of a file that is not there: says so and offers to take the
    /// card out of the library (a click did nothing before).
    fn missing_clicked(&self, card: &Rc<Card>) {
        // The file may have come back since the card was made.
        if card.path.is_file() {
            (self.on_open)(&card.path, None);
            return;
        }
        let dialog = adw::AlertDialog::builder()
            .heading("File Not Found")
            .body(format!(
                "{} is no longer there. It may have been moved, renamed or deleted.",
                card.path.display()
            ))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("remove", "Remove From Library")]);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let me = self.me.clone();
        let card = card.clone();
        dialog.connect_response(None, move |_, response| {
            if let (Some(library), "remove") = (me.upgrade(), response) {
                library.remove_cards(std::slice::from_ref(&card));
            }
        });
        dialog.present(Some(&self.page));
    }

    // ---- Picking documents ----

    /// The cards that are on show now, in the order of the grid.
    fn shown_cards(&self) -> Vec<Rc<Card>> {
        self.cards
            .borrow()
            .iter()
            .filter(|c| c.button.parent().is_some_and(|p| p.is_visible()))
            .cloned()
            .collect()
    }

    /// The cards that are picked and on show.
    fn picked(&self) -> Vec<Rc<Card>> {
        self.shown_cards()
            .into_iter()
            .filter(|c| c.picked.get())
            .collect()
    }

    fn picked_paths(&self) -> Vec<PathBuf> {
        self.picked().iter().map(|c| c.path.clone()).collect()
    }

    /// Selection mode was switched on or off.
    fn selecting_changed(&self) {
        let on = self.select.is_active();
        self.preview.hide_now();
        self.cancel_hover();
        *self.anchor.borrow_mut() = None;
        for card in self.cards.borrow().iter() {
            card.set_selecting(on);
        }
        self.toolbar.set_reveal_bottom_bars(on);
        self.selection_changed();
    }

    /// The count and the buttons of the bottom bar follow what is picked.
    fn selection_changed(&self) {
        let n = self.picked().len();
        self.selected_label.set_label(&if n == 0 {
            "Select documents".to_string()
        } else {
            format!("{n} selected")
        });
        for button in [
            self.add_to.upcast_ref::<gtk::Widget>(),
            self.edit.upcast_ref(),
            self.remove.upcast_ref(),
            self.remove_from.upcast_ref(),
        ] {
            button.set_sensitive(n > 0);
        }
        self.remove_from
            .set_visible(self.current.borrow().is_some());
    }

    /// Ctrl+A: everything on show is picked (and selection mode starts).
    fn select_all(&self) {
        if !self.select.is_active() {
            self.select.set_active(true);
        }
        for card in self.shown_cards() {
            card.set_picked(true);
        }
        self.selection_changed();
    }

    // ---- Removing from the library ----

    /// The trash button of the bottom bar: one document goes at once, several after a question.
    fn remove_picked(&self) {
        let picked = self.picked();
        match picked.len() {
            0 => {}
            1 => self.remove_cards(&picked),
            n => {
                let dialog = adw::AlertDialog::builder()
                    .heading(format!("Remove {n} Documents from the Library?"))
                    .body("The files stay where they are, only the library forgets them.")
                    .close_response("cancel")
                    .build();
                dialog.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
                dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
                let me = self.me.clone();
                dialog.connect_response(None, move |_, response| {
                    if let (Some(library), "remove") = (me.upgrade(), response) {
                        let picked = library.picked();
                        library.remove_cards(&picked);
                    }
                });
                dialog.present(Some(&self.page));
            }
        }
    }

    /// Takes documents out of the library. The files stay on the disk. A toast with an Undo
    /// button says so.
    fn remove_cards(&self, cards: &[Rc<Card>]) {
        let removed: Vec<settings::RemovedDocument> = {
            let mut settings = self.settings.borrow_mut();
            cards
                .iter()
                .map(|card| settings.take_document(&card.path))
                .collect()
        };
        for card in cards {
            self.cards.borrow_mut().retain(|c| !Rc::ptr_eq(c, card));
            if let Some(child) = card.button.parent() {
                self.grid.remove(&child);
            }
        }
        self.preview.hide_now();
        self.refresh_collections();
        self.update_stack();
        self.save_settings();
        self.refresh_shelf();
        self.selection_changed();
        let message = match cards.len() {
            1 => format!(
                "\u{201c}{}\u{201d} removed from the library",
                cards[0].shown()
            ),
            n => format!("{} removed from the library", documents(n)),
        };
        let toast = adw::Toast::new(&message);
        toast.set_button_label(Some("Undo"));
        let me = self.me.clone();
        toast.connect_button_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.restore_removed(&removed);
            }
        });
        self.toasts.add_toast(toast);
    }

    /// The Undo of a removal: the documents come back where they were, with their tags,
    /// cover, reading place and collections.
    fn restore_removed(&self, removed: &[settings::RemovedDocument]) {
        // Each place was noted after the documents taken before it had gone, so they come
        // back in the opposite order of their removal.
        for r in removed.iter().rev() {
            let placed = self.settings.borrow_mut().restore_document(r);
            if let Some(index) = placed {
                let index = index.min(self.cards.borrow().len());
                self.insert_card(r.path(), index as i32);
            }
        }
        self.refresh_collections();
        self.apply_filter();
        self.update_stack();
        self.save_settings();
        self.refresh_shelf();
    }

    /// Connects the buttons, the keys and the drop of files.
    fn wire(&self, new_collection: &gtk::Button) {
        let me = self.me.clone();
        self.select.connect_toggled(move |_| {
            if let Some(library) = me.upgrade() {
                library.selecting_changed();
            }
        });
        let me = self.me.clone();
        new_collection.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.ask_new_collection(false);
            }
        });
        let me = self.me.clone();
        self.back.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.close_collection();
            }
        });
        let me = self.me.clone();
        self.remove.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.remove_picked();
            }
        });
        let me = self.me.clone();
        self.edit.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.edit_picked();
            }
        });
        let me = self.me.clone();
        self.remove_from.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.remove_picked_from_collection();
            }
        });
        let me = self.me.clone();
        self.add_to.set_create_popup_func(move |button| {
            if let Some(library) = me.upgrade() {
                library.fill_add_menu(button);
            }
        });
        // Escape leaves selection mode; Ctrl+A picks everything on show. The keys are caught
        // on the window, so that they work whatever has the focus (a button that has just
        // been hidden leaves it nowhere), and only while the library is on show.
        let me = self.me.clone();
        self.page.connect_map(move |page| {
            let (Some(library), Some(window)) = (me.upgrade(), page.root()) else {
                return;
            };
            if library.keys_added.replace(true) {
                return;
            }
            let keys = gtk::EventControllerKey::new();
            let me = library.me.clone();
            keys.connect_key_pressed(move |_, key, _, state| {
                let Some(library) = me.upgrade().filter(|l| l.page.is_mapped()) else {
                    return glib::Propagation::Proceed;
                };
                if key == gdk::Key::Escape && library.select.is_active() {
                    library.select.set_active(false);
                    glib::Propagation::Stop
                } else if state.contains(gdk::ModifierType::CONTROL_MASK)
                    && matches!(key, gdk::Key::a | gdk::Key::A)
                {
                    library.select_all();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            window.add_controller(keys);
        });
    }

    // ---- Dragging ----

    /// A drag is about to start on `card`: it carries all picked documents when it is one of
    /// them, otherwise only itself.
    fn prepare_drag(&self, card: &Rc<Card>) {
        let paths = if self.select.is_active() && card.picked.get() {
            self.picked_paths()
        } else {
            vec![card.path.clone()]
        };
        *self.dragged.borrow_mut() = paths;
    }

    /// The drag has started: no preview, and the drag icon is the cover with a count.
    fn drag_began(&self, card: &Rc<Card>, drag: &gdk::Drag) {
        self.dragging.set(true);
        self.cancel_hover();
        self.preview.hide_now();
        let count = self.dragged.borrow().len();
        // Like the covers themselves: a frame of fixed size with the picture laid over it.
        let picture = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Cover)
            .build();
        picture.set_paintable(card.view.paintable().as_ref());
        let overlay = gtk::Overlay::builder()
            .child(&gtk::Box::builder().build())
            .width_request(96)
            .height_request(136)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card"])
            .build();
        overlay.add_overlay(&picture);
        if count > 1 {
            let badge = gtk::Label::builder()
                .label(count.to_string())
                .halign(gtk::Align::End)
                .valign(gtk::Align::Start)
                .margin_top(4)
                .margin_end(4)
                .css_classes(["osd", "numeric", "heading", "remove-badge"])
                .build();
            overlay.add_overlay(&badge);
        }
        if let Ok(icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
            icon.set_child(Some(&overlay));
        }
    }

    // ---- Collections ----

    /// Builds the folder tiles again from the settings.
    fn refresh_collections(&self) {
        self.tiles.remove_all();
        let collections = self.settings.borrow().collections().to_vec();
        for collection in &collections {
            self.tiles.append(&self.tile(collection));
        }
        let open = self.current.borrow().clone();
        match open {
            Some(name) if !collections.iter().any(|c| c.name == name) => self.close_collection(),
            _ => {
                self.show_shelf();
                self.update_stack();
            }
        }
    }

    /// The folder tile of a collection: click opens it, documents dropped on it join it, the
    /// menu button (or a right click) renames or deletes it.
    fn tile(&self, collection: &Collection) -> gtk::Box {
        let name = collection.name.clone();
        let icon = gtk::Image::builder()
            .icon_name("folder-symbolic")
            .pixel_size(32)
            .build();
        let title = gtk::Label::builder()
            .label(&name)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(16)
            .css_classes(["heading"])
            .build();
        let count = gtk::Label::builder()
            .label(documents(collection.documents.len()))
            .xalign(0.0)
            .css_classes(["caption", "dim-label", "numeric"])
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .build();
        text.append(&title);
        text.append(&count);
        let inner = gtk::Box::builder()
            .spacing(12)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        inner.append(&icon);
        inner.append(&text);
        let open = gtk::Button::builder()
            .child(&inner)
            .hexpand(true)
            .css_classes(["flat"])
            .tooltip_text(format!("Open {name}"))
            .build();
        open.update_property(&[gtk::accessible::Property::Label(&format!(
            "{name}, {}",
            documents(collection.documents.len())
        ))]);
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .margin_end(6)
            .css_classes(["flat", "circular"])
            .tooltip_text("Collection Options")
            .build();
        menu.update_property(&[gtk::accessible::Property::Label(&format!(
            "Options for {name}"
        ))]);
        let popover = gtk::Popover::new();
        let entries = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        for (label, rename) in [("Rename…", true), ("Delete…", false)] {
            let b = gtk::Button::builder()
                .label(label)
                .css_classes(["flat"])
                .build();
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            let me = self.me.clone();
            let popover = popover.clone();
            let name = name.clone();
            b.connect_clicked(move |_| {
                popover.popdown();
                if let Some(library) = me.upgrade() {
                    if rename {
                        library.ask_rename_collection(&name);
                    } else {
                        library.ask_delete_collection(&name);
                    }
                }
            });
            entries.append(&b);
        }
        popover.set_child(Some(&entries));
        menu.set_popover(Some(&popover));

        let tile = gtk::Box::builder()
            .width_request(240)
            .css_classes(["card", "folder-tile"])
            .build();
        tile.append(&open);
        tile.append(&menu);

        let me = self.me.clone();
        let opened = name.clone();
        open.connect_clicked(move |_| {
            if let Some(library) = me.upgrade() {
                library.open_collection(&opened);
            }
        });
        let right = gtk::GestureClick::builder().button(3).build();
        let menu_for_click = menu.clone();
        right.connect_pressed(move |_, _, _, _| menu_for_click.popup());
        tile.add_controller(right);

        // Documents dropped on the tile join the collection.
        let target = gtk::DropTarget::new(String::static_type(), gdk::DragAction::COPY);
        let me = self.me.clone();
        target
            .connect_accept(move |_, _| me.upgrade().is_some_and(|library| library.dragging.get()));
        let hovered = tile.clone();
        target.connect_enter(move |_, _, _| {
            hovered.add_css_class("drop-hover");
            gdk::DragAction::COPY
        });
        let hovered = tile.clone();
        target.connect_leave(move |_| hovered.remove_css_class("drop-hover"));
        let me = self.me.clone();
        let dropped = tile.clone();
        let target_name = name;
        target.connect_drop(move |_, _, _, _| {
            dropped.remove_css_class("drop-hover");
            let Some(library) = me.upgrade() else {
                return false;
            };
            let paths = library.dragged.borrow().clone();
            library.add_to_collection(&target_name, &paths);
            true
        });
        tile.add_controller(target);
        tile
    }

    /// Puts documents into a collection, tells how many joined it, and keeps the settings.
    fn add_to_collection(&self, name: &str, paths: &[PathBuf]) {
        let added = self.settings.borrow_mut().add_to_collection(name, paths);
        if added == 0 {
            self.toast(&format!("Already in {name}"));
            return;
        }
        self.save_settings();
        self.refresh_collections();
        self.toast(&format!("{} added to {name}", documents(added)));
    }

    /// The popover of the bottom bar's folder button: the collections, and a new one.
    fn fill_add_menu(&self, button: &gtk::MenuButton) {
        let popover = gtk::Popover::new();
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        let collections = self.settings.borrow().collections().to_vec();
        let item = |label: &str| {
            let b = gtk::Button::builder()
                .label(label)
                .css_classes(["flat"])
                .build();
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            b
        };
        for collection in &collections {
            let b = item(&collection.name);
            let me = self.me.clone();
            let popover = popover.clone();
            let name = collection.name.clone();
            b.connect_clicked(move |_| {
                popover.popdown();
                if let Some(library) = me.upgrade() {
                    let paths = library.picked_paths();
                    library.add_to_collection(&name, &paths);
                }
            });
            list.append(&b);
        }
        if !collections.is_empty() {
            list.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        let new = item("New Collection…");
        let me = self.me.clone();
        let menu = popover.clone();
        new.connect_clicked(move |_| {
            menu.popdown();
            if let Some(library) = me.upgrade() {
                library.ask_new_collection(true);
            }
        });
        list.append(&new);
        popover.set_child(Some(&list));
        button.set_popover(Some(&popover));
    }

    /// "New Collection": asks for a name; the picked documents join it when `with_picked`.
    fn ask_new_collection(&self, with_picked: bool) {
        let me = self.me.clone();
        self.ask_name(
            "New Collection",
            "",
            "Create",
            move |library, name| {
                let made = library.settings.borrow_mut().create_collection(&name);
                match made {
                    Ok(name) => {
                        library.save_settings();
                        library.refresh_collections();
                        if with_picked {
                            let paths = library.picked_paths();
                            library.add_to_collection(&name, &paths);
                        }
                    }
                    Err(e) => library.toast(&e),
                }
            },
            me,
        );
    }

    fn ask_rename_collection(&self, old: &str) {
        let old = old.to_string();
        let me = self.me.clone();
        let from = old.clone();
        self.ask_name(
            "Rename Collection",
            &old,
            "Rename",
            move |library, name| {
                let renamed = library
                    .settings
                    .borrow_mut()
                    .rename_collection(&from, &name);
                match renamed {
                    Ok(new) => {
                        if library.current.borrow().as_deref() == Some(from.as_str()) {
                            *library.current.borrow_mut() = Some(new);
                            library.update_heading();
                        }
                        library.save_settings();
                        library.refresh_collections();
                    }
                    Err(e) => library.toast(&e),
                }
            },
            me,
        );
    }

    /// The name dialog shared by New and Rename: Create is only possible with a name that
    /// no other collection has.
    fn ask_name(
        &self,
        heading: &str,
        initial: &str,
        accept: &str,
        done: impl Fn(&Library, String) + 'static,
        me: Weak<Library>,
    ) {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .close_response("cancel")
            .default_response("ok")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("ok", accept)]);
        dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        let entry = gtk::Entry::builder()
            .text(initial)
            .placeholder_text("Name")
            .activates_default(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Collection name")]);
        dialog.set_extra_child(Some(&entry));
        let settings = self.settings.clone();
        let initial = initial.to_string();
        let check = {
            let dialog = dialog.clone();
            move |entry: &gtk::Entry| {
                let name = settings::tidy_collection_name(entry.text().as_str());
                let taken = name.as_ref().is_some_and(|n| {
                    settings.borrow().collections().iter().any(|c| {
                        c.name.to_lowercase() == n.to_lowercase()
                            && c.name.to_lowercase() != initial.to_lowercase()
                    })
                });
                dialog.set_response_enabled("ok", name.is_some() && !taken);
                if taken {
                    entry.add_css_class("error");
                    entry.set_tooltip_text(Some("There is a collection with this name already."));
                } else {
                    entry.remove_css_class("error");
                    entry.set_tooltip_text(None);
                }
            }
        };
        check(&entry);
        entry.connect_changed(check);
        let typed = entry.clone();
        dialog.connect_response(None, move |_, response| {
            if let (Some(library), "ok") = (me.upgrade(), response)
                && let Some(name) = settings::tidy_collection_name(typed.text().as_str())
            {
                done(&library, name);
            }
        });
        dialog.present(Some(&self.page));
        entry.grab_focus();
    }

    fn ask_delete_collection(&self, name: &str) {
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Delete the Collection {name}?"))
            .body("The documents stay in the library and on the disk.")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        let me = self.me.clone();
        let name = name.to_string();
        dialog.connect_response(None, move |_, response| {
            if let (Some(library), "delete") = (me.upgrade(), response) {
                library.settings.borrow_mut().delete_collection(&name);
                library.save_settings();
                library.refresh_collections();
                library.toast(&format!("Deleted the collection {name}"));
            }
        });
        dialog.present(Some(&self.page));
    }

    /// Shows only the documents of one collection.
    fn open_collection(&self, name: &str) {
        *self.current.borrow_mut() = Some(name.to_string());
        self.preview.hide_now();
        self.select.set_active(false);
        self.update_heading();
        self.apply_filter();
        self.show_shelf();
        self.update_stack();
    }

    /// Back to the whole library.
    fn close_collection(&self) {
        *self.current.borrow_mut() = None;
        self.select.set_active(false);
        self.update_heading();
        self.apply_filter();
        self.show_shelf();
        self.update_stack();
    }

    /// "Library", or "Collections › Name" with the way back.
    fn update_heading(&self) {
        let open = self.current.borrow().clone();
        self.back.set_visible(open.is_some());
        match open {
            Some(name) => self.title.set_label(&format!("Collections › {name}")),
            None => self.title.set_label("Library"),
        }
    }

    /// "Remove from Collection": the picked documents leave the open collection only.
    fn remove_picked_from_collection(&self) {
        let Some(name) = self.current.borrow().clone() else {
            return;
        };
        let paths = self.picked_paths();
        let gone = self
            .settings
            .borrow_mut()
            .remove_from_collection(&name, &paths);
        for card in self.picked() {
            card.set_picked(false);
        }
        self.save_settings();
        self.refresh_collections();
        self.apply_filter();
        self.update_stack();
        self.toast(&format!("{} removed from {name}", documents(gone)));
    }

    // ---- Editing several at once ----

    fn edit_picked(&self) {
        let targets: Vec<batch::Target> = self
            .picked()
            .iter()
            .map(|c| batch::Target {
                path: c.path.clone(),
                password: props::password_for(&self.passwords, &c.path),
            })
            .collect();
        self.preview.hide_now();
        let me = self.me.clone();
        batch::open(
            &self.page,
            targets,
            self.settings.clone(),
            self.busy.clone(),
            move |report| {
                if let Some(library) = me.upgrade() {
                    library.batch_done(&report);
                }
            },
        );
    }

    /// The documents were changed: covers, captions, search, shelf and collections follow.
    fn batch_done(&self, report: &batch::Report) {
        for path in &report.changed {
            self.redraw_cover(path);
        }
        self.refresh_collections();
        self.apply_filter();
        self.update_stack();
        self.refresh_shelf();
        self.toast(&match report.changed.len() {
            1 => "Changed the document".to_string(),
            n => format!("Changed {n} documents"),
        });
    }

    /// Picks up finished covers about 30 times a second while any are due.
    fn start_polling(&self) {
        if self.polling.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let Some(library) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            library.collect_covers();
            if library.pending.get() > 0 {
                glib::ControlFlow::Continue
            } else {
                library.polling.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    fn collect_covers(&self) {
        let mut arrived = false;
        while let Ok((path, result)) = self.results.try_recv() {
            self.pending.set(self.pending.get().saturating_sub(1));
            let card = self.cards.borrow().iter().find(|c| c.path == path).cloned();
            let Some(card) = card else { continue };
            match result {
                Ok(drawn) => {
                    card.locked.set(false);
                    card.set_title(drawn.title);
                    *card.page_sizes.borrow_mut() = drawn
                        .sizes
                        .iter()
                        .map(|&(w, h)| (f64::from(w), f64::from(h)))
                        .collect();
                    // A picture chosen as the cover is already on show.
                    let picture =
                        matches!(self.settings.borrow().cover(&path), CoverChoice::Image(_));
                    if let Some(page) = drawn.page
                        && !picture
                    {
                        let wide = page.width > page.height;
                        *card.whole_page.borrow_mut() =
                            wide.then(|| preview::texture(&page).upcast());
                        let texture = cover::texture(page);
                        card.view.set(Some(texture.upcast_ref()));
                        card.page_size
                            .set(drawn.shape.map(|(w, h)| (f64::from(w), f64::from(h))));
                    }
                    arrived = true;
                }
                Err(Failure::Locked) => {
                    card.locked.set(true);
                    card.view.set(None);
                    card.view.set_icon("system-lock-screen-symbolic");
                    arrived = true;
                }
                Err(Failure::Other(e)) => {
                    eprintln!("redsnout-editor: no cover for {}: {e}", path.display());
                }
            }
        }
        if arrived {
            self.apply_filter();
            self.refresh_shelf();
        }
    }
}

impl Card {
    /// What the preview card starts from, given the cover chosen for the document.
    fn art(&self, choice: CoverChoice) -> Option<preview::Art> {
        let shown = self.view.paintable()?;
        if matches!(choice, CoverChoice::Image(_)) {
            // A picture chosen as the cover is its own page.
            return Some(preview::Art {
                paintable: shown,
                page_size: None,
                page_sizes: self.page_sizes.borrow().clone(),
            });
        }
        let page_size = self.page_size.get();
        let whole = self.whole_page.borrow().clone();
        Some(preview::Art {
            paintable: whole.map_or(shown, |t| t.upcast()),
            page_size,
            page_sizes: self.page_sizes.borrow().clone(),
        })
    }

    fn new(path: &Path) -> Card {
        let name = display_name(path);
        let present = path.is_file();

        // The cover grows with its cell (see `fit_covers`); the card around it is the stock
        // card.
        let view = cover::View::new(
            (COVER_WIDTH, COVER_HEIGHT),
            if present {
                "x-office-document-symbolic"
            } else {
                "dialog-warning-symbolic"
            },
        );
        let badge = gtk::Image::builder()
            .icon_name("checkbox-symbolic")
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .can_target(false)
            .visible(false)
            .css_classes(["osd", "remove-badge"])
            .build();
        view.frame.add_overlay(&badge);

        let caption = gtk::Label::builder()
            .label(&name)
            .xalign(0.0)
            .yalign(0.0)
            .margin_start(8)
            .margin_end(8)
            .margin_top(8)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .max_width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let status = gtk::Label::builder()
            .label(if present { "" } else { "File not found" })
            .visible(!present)
            .xalign(0.0)
            .margin_start(8)
            .margin_end(8)
            .margin_bottom(8)
            .max_width_chars(1)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label", "numeric"])
            .build();
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        view.frame.remove_css_class("card");
        body.append(&view.frame);
        body.append(&caption);
        body.append(&status);

        let hover = if present {
            path.display().to_string()
        } else {
            format!("File not found: {}", path.display())
        };
        let button = gtk::Button::builder()
            .child(&body)
            .valign(gtk::Align::Start)
            .tooltip_text(&hover)
            .css_classes(["card"])
            .overflow(gtk::Overflow::Hidden)
            .build();
        if !present {
            button.add_css_class("dimmed");
        }
        button.update_property(&[gtk::accessible::Property::Label(&name)]);
        Card {
            path: path.to_path_buf(),
            name,
            title: RefCell::new(None),
            caption,
            locked: Cell::new(false),
            present,
            button,
            view,
            status,
            badge,
            picked: Cell::new(false),
            page_size: Cell::new(None),
            page_sizes: RefCell::new(Vec::new()),
            whole_page: RefCell::new(None),
        }
    }

    /// What the document is called here: the title in its PDF, or else its file name.
    fn shown(&self) -> String {
        self.title
            .borrow()
            .clone()
            .unwrap_or_else(|| self.name.clone())
    }

    /// The title the PDF carries (`None`: it has none, the file name shows instead).
    fn set_title(&self, title: Option<String>) {
        *self.title.borrow_mut() = title.filter(|t| !t.is_empty());
        let shown = self.shown();
        self.caption.set_label(&shown);
        self.button
            .update_property(&[gtk::accessible::Property::Label(&shown)]);
    }

    /// Shows the page the document was left on (`page` counted from 0), or nothing when it
    /// was never opened. A missing file keeps saying so.
    fn show_reading(&self, reading: Option<(usize, usize)>) {
        if !self.present {
            return;
        }
        match reading {
            Some((page, pages)) => {
                let page = if pages > 0 {
                    (page + 1).min(pages)
                } else {
                    page + 1
                };
                self.status.set_label(&shelf::page_text(page, pages));
                self.status.set_visible(true);
            }
            None => self.status.set_visible(false),
        }
    }

    /// Selection mode: every cover shows an empty mark; leaving it clears the picks.
    fn set_selecting(&self, on: bool) {
        self.badge.set_visible(on);
        self.set_picked(false);
    }

    fn set_picked(&self, on: bool) {
        self.picked.set(on);
        self.badge.set_icon_name(Some(if on {
            "checkbox-checked-symbolic"
        } else {
            "checkbox-symbolic"
        }));
        if on {
            self.button.add_css_class("picked");
        } else {
            self.button.remove_css_class("picked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_the_file_name_without_pdf() {
        assert_eq!(
            display_name(Path::new("/a/b/Report 2024.pdf")),
            "Report 2024"
        );
        assert_eq!(display_name(Path::new("/a/SCAN.PDF")), "SCAN");
        assert_eq!(display_name(Path::new("/a/notes.txt")), "notes.txt");
        assert_eq!(display_name(Path::new("/a/a.pdf.pdf")), "a.pdf");
        assert_eq!(display_name(Path::new("/a/.pdf")), "");
        assert_eq!(display_name(Path::new("/a/Şişli özet.pdf")), "Şişli özet");
        assert_eq!(display_name(Path::new("/a/çç")), "çç");
    }

    #[test]
    fn covers_fill_the_row() {
        // A phone: two covers, as wide as the room allows.
        assert_eq!(cover_grid(336), (2, 162));
        // Whole rows always add up to the width, give or take rounding.
        for width in 292..2000 {
            let (columns, cover) = cover_grid(width);
            let row = columns * cover + (columns - 1) * GRID_GAP;
            assert!(
                row <= width && width - row < columns,
                "{width}: {columns} x {cover}"
            );
            assert!(cover >= COVER_WIDTH * 3 / 4 || columns == 1);
        }
        // Too narrow for two: one cover as wide as the room.
        assert_eq!(cover_grid(200), (1, 200));
        // Wide: at most 12 covers.
        assert_eq!(cover_grid(5000).0, MOST_COLUMNS);
    }

    #[test]
    fn counts_in_words_and_ranges_of_picks() {
        assert_eq!(documents(0), "0 documents");
        assert_eq!(documents(1), "1 document");
        assert_eq!(documents(12), "12 documents");
        let order: Vec<PathBuf> = ["/a", "/b", "/c", "/d"].iter().map(PathBuf::from).collect();
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            range_between(&order, &p("/b"), &p("/d")),
            [p("/b"), p("/c"), p("/d")]
        );
        assert_eq!(
            range_between(&order, &p("/c"), &p("/a")),
            [p("/a"), p("/b"), p("/c")]
        );
        assert_eq!(range_between(&order, &p("/b"), &p("/b")), [p("/b")]);
        assert!(range_between(&order, &p("/b"), &p("/zzz")).is_empty());
    }

    #[test]
    fn only_pdf_files_are_taken() {
        assert!(is_pdf(Path::new("/a/b.pdf")));
        assert!(is_pdf(Path::new("/a/b.PDF")));
        assert!(is_pdf(Path::new("b.Pdf")));
        assert!(!is_pdf(Path::new("/a/b.pdf.txt")));
        assert!(!is_pdf(Path::new("/a/pdf")));
        assert!(!is_pdf(Path::new("/a/b.pdfx")));
        assert!(!is_pdf(Path::new("/a/folder/")));
    }

    #[test]
    fn search_ignores_case_and_matches_inside_the_name() {
        assert!(matches("Berkshire Letter", "berk"));
        assert!(matches("Berkshire Letter", "LETTER"));
        assert!(matches("Berkshire Letter", "shire let"));
        assert!(matches("anything", ""));
        assert!(!matches("Berkshire Letter", "tax"));
        assert!(matches("ŞİŞLİ özet", "özet"));
    }
}
