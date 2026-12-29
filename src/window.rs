//! The main window: the library, and the reader pushed on top of it while a document is open.
//!
//! Failures (a letter the engine cannot set, a file that cannot be written) appear as a short
//! notice at the bottom of the window, the GNOME way of reporting them.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::editing::{ActiveStyle, FormatChange};
use crate::flight::Flight;
use crate::library::{self, Library};
use crate::lock;
use crate::mainmenu;
use crate::newdoc::{self, NewDocSpec};
use crate::objectbar::{self, ObjectBar};
use crate::pages::{self, PageView, PictureWrap, ShapeChange, ShapeInfo, ShapeTool};
use crate::preview::{Launch, Rect};
use crate::props::{self, Passwords};
use crate::reader::{self, icon_button};
use crate::settings::Settings;
use crate::spellcheck::SpellChecker;
use pdfcraft_engine::{FontFamily, TextAlign, TextRenderMode, TextScript};
use pdfcraft_render::OpenError;

const LIBRARY_TITLE: &str = "Redsnout Editor";

/// Below this window width the side panel slides over the pages instead of squeezing them.
const WIDE: u32 = 800;

/// The narrowest the window can be: a phone's width.
const NARROWEST: i32 = 360;

/// Below this window width the reader's page controls move from the header bar into a bar at
/// the bottom.
const COMPACT: u32 = 700;

/// Below this window width (a phone held upright) the library's large card gets narrow.
const PHONE: u32 = 480;

/// The room between the buttons of the formatting row.
const ROW_SPACING: i32 = 2;

/// Something the reader does when a key or button asks for it.
type ReaderAction = fn(&reader::Reader);

/// The text colours of the GNOME palette: name (hover label), CSS class, RGB. The first
/// four are what is pinned in a new settings file; the popover's "more colours" part shows
/// the first eight of those that are not pinned at the moment.
pub const COLORS: [(&str, &str, [u8; 3]); 12] = [
    ("Black", "swatch-black", [0x00, 0x00, 0x00]),
    ("Red", "swatch-red", [0xe0, 0x1b, 0x24]),
    ("Blue", "swatch-blue", [0x1c, 0x71, 0xd8]),
    ("Green", "swatch-green", [0x26, 0xa2, 0x69]),
    ("Dark grey", "swatch-grey", [0x5e, 0x5c, 0x64]),
    ("Orange", "swatch-orange", [0xe6, 0x61, 0x00]),
    ("Purple", "swatch-purple", [0x81, 0x3d, 0x9c]),
    ("Brown", "swatch-brown", [0x86, 0x5e, 0x3c]),
    ("Yellow", "swatch-yellow", [0xe5, 0xa5, 0x0a]),
    ("Dark blue", "swatch-dark-blue", [0x1a, 0x5f, 0xb4]),
    ("Dark red", "swatch-dark-red", [0xa5, 0x1d, 0x2d]),
    ("Light blue", "swatch-light-blue", [0x62, 0xa0, 0xea]),
];

/// How many letters wide the font's name in the formatting row is.
const FONT_NAME_CHARS: i32 = 7;

/// How many palette colours stand in one row of the colour popover.
const PALETTE_COLUMNS: usize = 6;

/// The window: the library, with the reader pushed on top of it while a document is open.
#[derive(Clone)]
pub struct Window {
    window: adw::ApplicationWindow,
    nav: adw::NavigationView,
    reader: adw::NavigationPage,
    library: Rc<Library>,
    view: Rc<PageView>,
    ui: Rc<reader::Reader>,
    opener: Rc<Opener>,
}

/// Opens documents in the reader and remembers where each was left.
struct Opener {
    window: adw::ApplicationWindow,
    nav: adw::NavigationView,
    reader: adw::NavigationPage,
    view: Rc<PageView>,
    ui: Rc<reader::Reader>,
    settings: Rc<RefCell<Settings>>,
    /// The passwords given in this run (never stored).
    passwords: Passwords,
    /// The document being read, and when its file was last changed as it was opened.
    current: RefCell<Option<(PathBuf, Option<SystemTime>)>>,
    /// Base title of the open document (without the dirty bullet).
    title_base: RefCell<String>,
    /// The title the open document's PDF carries (the one the library shows and its
    /// properties change), once it is read; the file name stands in for it otherwise.
    doc_title: RefCell<Option<String>>,
    /// Counts the documents left: a document being opened is shown only if none was left since.
    loading: Cell<u64>,
    /// The page the document being opened starts at, instead of the one it was left on.
    start_page: Cell<Option<usize>>,
    /// The page flying from the library's preview card into the reader.
    flight: Rc<Flight>,
    /// Set once the user confirmed closing the window with unsaved changes handled.
    closing: Cell<bool>,
}

impl Window {
    pub fn new(app: &adw::Application) -> Self {
        let settings = Rc::new(RefCell::new(Settings::load()));
        let passwords = Passwords::default();
        let view = PageView::new();
        let picker = ColorPicker::new(settings.clone(), view.clone(), Paints::Text);
        let shape_line_picker = ColorPicker::new(settings.clone(), view.clone(), Paints::ShapeLine);
        let shape_fill_picker = ColorPicker::new(settings.clone(), view.clone(), Paints::ShapeFill);
        let toasts = adw::ToastOverlay::new();
        let ui = reader::build(&view);
        toasts.set_child(Some(ui.content()));
        let toolbar = adw::ToolbarView::new();
        let reader = adw::NavigationPage::with_tag(&toolbar, LIBRARY_TITLE, "reader");
        // Only the Back button leaves the reader, so that unsaved changes are always asked
        // about first (Escape and swipes would pop it directly).
        reader.set_can_pop(false);
        // Ctrl+A selects all the text of the document wherever the focus is in the reader, as
        // in a word processor: only the pages had it, so after opening a document (the focus
        // on a header button) or after a toolbar button it did nothing. A text field (search,
        // page number, font) keeps Ctrl+A for its own text: it takes the key first.
        let select_keys = gtk::EventControllerKey::new();
        let me_view = Rc::downgrade(&view);
        let me_ui = Rc::downgrade(&ui);
        select_keys.connect_key_pressed(move |_, key, _, mods| {
            let control = mods.contains(gdk::ModifierType::CONTROL_MASK)
                && !mods.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK);
            let reading = me_ui.upgrade().is_some_and(|ui| !ui.organizing());
            if control
                && key.to_lower() == gdk::Key::a
                && reading
                && let Some(view) = me_view.upgrade()
                && view.has_document()
            {
                // With the search bar open and used last, its entry takes it.
                if !me_ui
                    .upgrade()
                    .is_some_and(|ui| ui.search_takes_select_all())
                {
                    view.select_all();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        toolbar.add_controller(select_keys);

        let nav = adw::NavigationView::new();
        nav.set_pop_on_escape(false);
        // The page flying from a preview card into the reader goes over everything.
        let flight = Flight::new();
        let stage = gtk::Overlay::new();
        stage.set_child(Some(&nav));
        stage.add_overlay(flight.widget());

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(LIBRARY_TITLE)
            .default_width(1080)
            .default_height(850)
            .width_request(NARROWEST)
            .content(&stage)
            .build();
        // Whether the search bar or the pages had the keyboard last (see
        // `Reader::search_takes_select_all`).
        let me_ui = Rc::downgrade(&ui);
        window.connect_focus_widget_notify(move |window| {
            if let Some(ui) = me_ui.upgrade() {
                ui.note_focus(gtk::prelude::GtkWindowExt::focus(window).as_ref());
            }
        });

        // Escape ends the text box or objects tool picked in the toolbar. A click on a toolbar
        // button leaves the keyboard focus off the page, so the key is taken here, before it is
        // handed on; not while a dialog, a menu or a text field has it.
        let escape = gtk::EventControllerKey::new();
        escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (weak_window, weak_view) = (window.downgrade(), Rc::downgrade(&view));
        escape.connect_key_pressed(move |_, key, _, mods| {
            let (Some(window), Some(view)) = (weak_window.upgrade(), weak_view.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let in_popup = gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|w| {
                w.is::<gtk::Editable>() || w.ancestor(gtk::Popover::static_type()).is_some()
            });
            if key == gdk::Key::Escape
                && mods.is_empty()
                && window.visible_dialog().is_none()
                && !in_popup
                && view.escape_tool()
            {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(escape);

        let bar_controls = format_row(
            &window,
            [&picker, &shape_line_picker, &shape_fill_picker],
            &view,
            &settings,
            ui.zoom_button(),
        );
        ui.add_view_setting(&objectbar::view_settings(
            &view,
            &bar_controls.objects,
            &settings,
        ));
        toolbar.add_top_bar(ui.header());
        toolbar.add_top_bar(&bar_controls.row);
        toolbar.add_top_bar(ui.organize_bar());
        // The page tools take the place of the formatting icons.
        ui.organize_bar()
            .bind_property("visible", &bar_controls.row, "visible")
            .invert_boolean()
            .sync_create()
            .build();
        toolbar.add_top_bar(ui.search_bar());
        toolbar.add_bottom_bar(ui.bottom_bar());
        toolbar.set_reveal_bottom_bars(false);
        toolbar.set_content(Some(&toasts));

        // Libadwaita applies one breakpoint at a time, so each size range has its own, with
        // everything that range needs. Narrow (up to 800 px): the side panel slides over the
        // pages instead of squeezing them. Compact (up to 700 px): the page controls and
        // the view button move from the header bar to a bottom bar. Phone
        // (up to 480 px): the library's large card gets narrow too.
        let range = |condition: &str, compact: bool| {
            let breakpoint = adw::Breakpoint::new(
                adw::BreakpointCondition::parse(condition).expect("a valid breakpoint condition"),
            );
            breakpoint.add_setter(ui.widget(), "collapsed", Some(&true.to_value()));
            if compact {
                breakpoint.add_setter(&toolbar, "reveal-bottom-bars", Some(&true.to_value()));
            }
            window.add_breakpoint(breakpoint.clone());
            breakpoint
        };
        let _narrow = range(
            &format!("min-width: {}px and max-width: {WIDE}px", COMPACT + 1),
            false,
        );
        let compact = range(
            &format!("min-width: {}px and max-width: {COMPACT}px", PHONE + 1),
            true,
        );
        let phone = range(&format!("max-width: {PHONE}px"), true);
        phone.add_setter(
            ui.organize_bar(),
            "child-spacing",
            Some(&ROW_SPACING.to_value()),
        );
        let bars = ui.clone();

        let opener = Rc::new(Opener {
            window: window.clone(),
            nav: nav.clone(),
            reader: reader.clone(),
            view: view.clone(),
            ui: ui.clone(),
            settings: settings.clone(),
            passwords: passwords.clone(),
            current: RefCell::new(None),
            title_base: RefCell::new(String::from(LIBRARY_TITLE)),
            doc_title: RefCell::new(None),
            loading: Cell::new(0),
            start_page: Cell::new(None),
            flight,
            closing: Cell::new(false),
        });
        let library = {
            let (open, held) = (opener.clone(), opener.clone());
            Library::new(
                settings,
                passwords,
                // The reader holds a document while it is on screen; the library cannot be
                // used then, but a document still held must not be changed under it.
                move |path| {
                    held.current
                        .borrow()
                        .as_ref()
                        .is_some_and(|(open, _)| open == path)
                },
                move |path, from_card| open.open_at(path, from_card),
            )
        };
        nav.push(library.page());
        // A phone has no use for minimise and maximise.
        for header in [ui.header(), library.header()] {
            phone.add_setter(header, "decoration-layout", Some(&":close".to_value()));
        }
        // Which breakpoint is in force decides the bottom bar and the library's large card.
        let shelf = library.clone();
        let refocus = Rc::downgrade(&view);
        window.connect_current_breakpoint_notify(move |window| {
            // The side panel's change of place takes the keyboard focus from the page: the
            // caret was gone, letters typed went nowhere and Space pressed the Organize Pages
            // button the focus went to. It goes back to the page once the change is done.
            let in_field = gtk::prelude::GtkWindowExt::focus(window).is_some_and(|w| {
                w.is::<gtk::Editable>() || w.ancestor(gtk::Popover::static_type()).is_some()
            });
            if !in_field && let Some(view) = refocus.upgrade() {
                // After the next frames: the panel and bars are laid out anew then.
                glib::timeout_add_local_once(Duration::from_millis(200), move || view.keep_focus());
            }
            let current = window.current_breakpoint();
            bars.set_compact(
                current.as_ref() == Some(&compact) || current.as_ref() == Some(&phone),
            );
            bars.set_phone(current.as_ref() == Some(&phone));
            shelf.set_narrow(current.as_ref() == Some(&phone));
        });

        let this = Self {
            window,
            nav,
            reader,
            library,
            view,
            ui,
            opener,
        };

        let action = gio::SimpleAction::new("new-doc", None);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            me.new_document(|me| me.create_document(&NewDocSpec::default()));
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("new-doc-setup", None);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            me.new_document(|me| {
                let window = me.window.clone();
                newdoc::show_dialog(&window, move |spec| me.create_document(&spec));
            });
        });
        this.window.add_action(&action);
        // Ctrl+O: in the library, PDFs to add to it; with a document open, another one to open
        // in its place (asking first about unsaved changes).
        let action = gio::SimpleAction::new("add", None);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            if me.in_reader() {
                me.choose_and_open();
            } else {
                me.library.choose_files(&me.window);
            }
        });
        this.window.add_action(&action);
        // Ctrl+W: the document is closed, back to the library (asking about unsaved changes).
        let action = gio::SimpleAction::new("close-doc", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            if me.ui.organizing() {
                me.organize(false);
            }
            me.go_back();
        });
        this.window.add_action(&action);
        // Ctrl+Q: Redsnout Editor ends, as when its window is closed (asking about unsaved changes).
        let action = gio::SimpleAction::new("quit", None);
        let me = this.clone();
        action.connect_activate(move |_, _| me.window.close());
        this.window.add_action(&action);
        // The main menu's Keyboard Shortcuts (Ctrl+?) and About Redsnout Editor.
        let action = gio::SimpleAction::new("shortcuts", None);
        let me = this.clone();
        action.connect_activate(move |_, _| mainmenu::show_shortcuts(&me.window));
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("about", None);
        let me = this.clone();
        action.connect_activate(move |_, _| mainmenu::show_about(&me.window));
        this.window.add_action(&action);
        // F11: the window fills the screen, or no longer does.
        let action = gio::SimpleAction::new("fullscreen", None);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            me.window.set_fullscreened(!me.window.is_fullscreen());
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("search", None);
        let me = this.clone();
        // Ctrl+F: the search of the screen being shown.
        action.connect_activate(move |_, _| {
            if me.in_reader() {
                me.organize(false);
                me.ui.open_search();
            } else {
                me.library.focus_search();
            }
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("replace", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            if me.in_reader() {
                me.organize(false);
                me.ui.open_replace();
            }
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("back", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| me.go_back());
        this.window.add_action(&action);
        // F9 and the zoom keys belong to the reader.
        let reader_actions: [(&str, ReaderAction); 4] = [
            ("panel", reader::Reader::toggle_panel),
            ("zoom-in", reader::Reader::zoom_in),
            ("zoom-out", reader::Reader::zoom_out),
            ("zoom-fit", reader::Reader::zoom_fit),
        ];
        for (name, run) in reader_actions {
            let action = gio::SimpleAction::new(name, None);
            action.set_enabled(false);
            let ui = this.ui.clone();
            action.connect_activate(move |_, _| run(&ui));
            this.window.add_action(&action);
        }

        // The Organize Pages view, instead of the pages to read.
        let action = gio::SimpleAction::new_stateful("organize", None, &false.to_variant());
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| me.organize(!me.ui.organizing()));
        this.window.add_action(&action);

        // Which screen is showing decides what the shortcuts do and what the title says.
        let me = this.clone();
        this.nav.connect_visible_page_notify(move |_| {
            let in_reader = me.in_reader();
            enable(&me.window, "back", in_reader);
            enable(&me.window, "close-doc", in_reader);
            enable(&me.window, "replace", in_reader);
            enable(&me.window, "save-as", in_reader && me.view.has_document());
            enable(&me.window, "print", in_reader && me.view.has_document());
            enable(&me.window, "organize", in_reader && me.view.has_document());
            // A document whose security settings forbid changes has no editing tools.
            let editing = in_reader && me.view.may_change();
            enable(&me.window, "add-text-box", editing);
            enable(&me.window, "select-objects", editing);
            enable(&me.window, "spelling", editing);
            for name in ["panel", "zoom-in", "zoom-out", "zoom-fit"] {
                enable(&me.window, name, in_reader);
            }
            enable(&me.window, "add-picture", editing);
            enable(&me.window, "insert-shape", editing);
            if !in_reader {
                me.window.set_title(Some(LIBRARY_TITLE));
                // Left the reader: keep the page, and draw the cover again if the file
                // was saved while it was open.
                if let Some(path) = me.opener.leave() {
                    me.library.redraw_cover(&path);
                }
                me.library.redraw_unlocked();
                me.library.refresh_shelf();
            }
        });
        // Close-window unsaved-changes protection: never silently lose edits!
        let me = this.clone();
        this.window.connect_close_request(move |_| {
            if me.opener.closing.get() {
                me.opener.leave();
                return glib::Propagation::Proceed;
            }
            if me.in_reader() {
                me.view.finish_typing();
                if me.view.is_dirty() {
                    me.confirm_unsaved("Save changes before closing?", move |w| {
                        w.opener.closing.set(true);
                        w.opener.leave();
                        w.window.close();
                    });
                    return glib::Propagation::Stop;
                }
            }
            me.opener.leave();
            glib::Propagation::Proceed
        });

        for (name, run) in [
            ("undo", PageView::undo as fn(&PageView)),
            ("redo", PageView::redo),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.set_enabled(false);
            let view = this.view.clone();
            action.connect_activate(move |_, _| run(&view));
            this.window.add_action(&action);
        }
        let action = gio::SimpleAction::new("save", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| me.save_current(None));
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("save-as", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| me.choose_save_as(None));
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("print", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| {
            let view = Rc::downgrade(&me.view);
            let tell: Rc<dyn Fn(&str)> = Rc::new(move |message: &str| {
                if let Some(view) = view.upgrade() {
                    view.notify(message);
                }
            });
            crate::print::print(&me.window, &me.view, tell);
        });
        this.window.add_action(&action);

        let action = gio::SimpleAction::new("spelling", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| show_spellcheck_dialog(&me.window, &me.view));
        this.window.add_action(&action);

        // The tool that selects whole text boxes, pictures and shapes.
        let action = gio::SimpleAction::new_stateful("select-objects", None, &false.to_variant());
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| view.set_object_mode(!view.object_mode()));
        this.window.add_action(&action);

        // Add Text Box toggle tool.
        let action = gio::SimpleAction::new_stateful("add-text-box", None, &false.to_variant());
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| {
            view.set_add_text_mode(!view.add_text_mode());
        });
        this.window.add_action(&action);

        // Pictures: Add opens the file picker; Remove needs a picture selected.
        let action = gio::SimpleAction::new("add-picture", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| me.choose_picture());
        this.window.add_action(&action);
        // Shapes: the menu's choice turns the pointer into a cross that draws one.
        let action = gio::SimpleAction::new("insert-shape", Some(glib::VariantTy::STRING));
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, value| {
            if let Some(tool) = value
                .and_then(|v| v.get::<String>())
                .and_then(|name| ShapeTool::from_name(&name))
            {
                view.set_shape_tool(tool);
            }
        });
        this.window.add_action(&action);
        // The selected shapes' line width in points ("0": no line) and fill.
        let action = gio::SimpleAction::new_stateful(
            "shape-width",
            Some(glib::VariantTy::STRING),
            &"".to_variant(),
        );
        let view = this.view.clone();
        action.connect_activate(move |_, value| {
            if let Some(width) = value
                .and_then(|v| v.get::<String>())
                .and_then(|w| w.parse().ok())
            {
                view.set_shape_style(&[ShapeChange::Width(width)]);
            }
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("shape-no-fill", None);
        let view = this.view.clone();
        action.connect_activate(move |_, _| view.set_shape_style(&[ShapeChange::Fill(None)]));
        this.window.add_action(&action);
        for (name, picker) in [
            ("shape-line-color", shape_line_picker),
            ("shape-fill-color", shape_fill_picker),
        ] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            action.connect_activate(move |_, value| {
                if let Some(rgb) = value
                    .and_then(|v| v.get::<String>())
                    .and_then(|hex| parse_hex(&hex))
                {
                    picker.pick(rgb);
                }
            });
            this.window.add_action(&action);
        }
        let action = gio::SimpleAction::new("remove-picture", None);
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| view.remove_picture());
        this.window.add_action(&action);
        // The selected picture lies on top ("front"), the text moves below it ("below") or flows
        // around it ("around").
        let action = gio::SimpleAction::new_stateful(
            "picture-wrap",
            Some(glib::VariantTy::STRING),
            &"".to_variant(),
        );
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, value| {
            if let Some(mode) = value
                .and_then(|v| v.get::<String>())
                .and_then(|m| PictureWrap::from_name(&m))
            {
                view.set_picture_wrap(mode);
            }
        });
        this.window.add_action(&action);
        for (name, change) in [
            ("smaller", FormatChange::Size(-1.0)),
            ("larger", FormatChange::Size(1.0)),
            ("clear-formatting", FormatChange::ClearFormatting),
            ("indent", FormatChange::Indent),
            ("outdent", FormatChange::Outdent),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.set_enabled(false);
            let view = this.view.clone();
            action.connect_activate(move |_, _| view.format(change.clone()));
            this.window.add_action(&action);
        }
        // The formats that are on or off.
        for (name, change) in [
            ("bold", FormatChange::Bold),
            ("italic", FormatChange::Italic),
            ("underline", FormatChange::Underline),
            ("strikethrough", FormatChange::Strikethrough),
            ("superscript", FormatChange::Superscript),
            ("subscript", FormatChange::Subscript),
            ("bullet-list", FormatChange::ToggleBulletList),
            ("numbered-list", FormatChange::ToggleNumberedList),
        ] {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            action.set_enabled(false);
            let view = this.view.clone();
            action.connect_activate(move |_, _| view.format(change.clone()));
            this.window.add_action(&action);
        }
        // Text alignment linked toggle group.
        let action = gio::SimpleAction::new_stateful(
            "align",
            Some(glib::VariantTy::STRING),
            &"".to_variant(),
        );
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, value| {
            let align = match value.and_then(|v| v.get::<String>()).as_deref() {
                Some("left") => Some(TextAlign::Left),
                Some("center") => Some(TextAlign::Center),
                Some("right") => Some(TextAlign::Right),
                Some("justify") => Some(TextAlign::Justify),
                _ => None,
            };
            if let Some(align) = align {
                view.format(FormatChange::Align(align));
            }
        });
        this.window.add_action(&action);
        // The paint roller, its keys, and links.
        let action = gio::SimpleAction::new_stateful("paint-format", None, &false.to_variant());
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| {
            view.toggle_painting();
            view.focus_editor();
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("copy-format", None);
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| {
            view.copy_formatting();
        });
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("paste-format", None);
        action.set_enabled(false);
        let view = this.view.clone();
        action.connect_activate(move |_, _| view.paste_formatting());
        this.window.add_action(&action);
        let action = gio::SimpleAction::new("link", None);
        action.set_enabled(false);
        let me = this.clone();
        action.connect_activate(move |_, _| crate::links::show_dialog(&me.window, &me.view));
        this.window.add_action(&action);

        // The target is the colour's hex code ("1a5fb4"): the pinned and the extra swatches
        // all use this action, and it also pins the colour.
        let action = gio::SimpleAction::new("color", Some(glib::VariantTy::STRING));
        action.set_enabled(false);
        action.connect_activate(move |_, value| {
            if let Some(rgb) = value
                .and_then(|v| v.get::<String>())
                .and_then(|hex| parse_hex(&hex))
            {
                picker.pick(rgb);
            }
        });
        this.window.add_action(&action);

        let weak = this.window.downgrade();
        let me = Rc::downgrade(&this.view);
        let opener_for_change = this.opener.clone();
        let nav_for_change = this.nav.clone();
        let reader_for_change = this.reader.clone();
        let ui_for_change = this.ui.clone();
        this.view.connect_change(move || {
            if let (Some(window), Some(view)) = (weak.upgrade(), me.upgrade()) {
                let has_doc = view.has_document();
                let in_reader = nav_for_change.visible_page().as_ref() == Some(&reader_for_change);
                enable(&window, "undo", view.can_undo());
                enable(&window, "redo", view.can_redo());
                enable(
                    &window,
                    "save",
                    has_doc && (view.is_dirty() || !view.has_path()),
                );
                enable(&window, "save-as", in_reader && has_doc);
                enable(&window, "print", in_reader && has_doc);
                let organizing = ui_for_change.organizing();
                enable(&window, "organize", in_reader && (has_doc || organizing));
                // A document whose security settings forbid changes has no editing tools: its
                // font and size boxes looked ready to use.
                let may_change = view.may_change();
                let tools = in_reader && may_change && !organizing;
                enable(&window, "add-text-box", tools);
                set_state(&window, "add-text-box", view.add_text_mode());
                enable(&window, "select-objects", tools);
                enable(&window, "spelling", tools);
                set_state(&window, "select-objects", view.object_mode());
                bar_controls.objects.refresh();
                enable(&window, "remove-picture", view.picture_selected());
                let wrap = view.picture_wrap();
                enable(&window, "picture-wrap", wrap.is_some());
                if let Some(action) = window
                    .lookup_action("picture-wrap")
                    .and_downcast::<gio::SimpleAction>()
                {
                    let mode = wrap.map_or("", PictureWrap::name);
                    action.set_state(&mode.to_variant());
                }
                enable(&window, "add-picture", in_reader && may_change);
                enable(&window, "insert-shape", tools);
                let shape = view.shape_info().filter(|_| may_change);
                set_width_state(&window, shape.map(|s| s.width));
                let style = view.active_style().filter(|_| may_change);
                let can_format = style.is_some();
                for name in [
                    "bold",
                    "italic",
                    "underline",
                    "strikethrough",
                    "superscript",
                    "subscript",
                    "indent",
                    "outdent",
                    "color",
                    "smaller",
                    "larger",
                    "clear-formatting",
                    "align",
                    "bullet-list",
                    "numbered-list",
                    "copy-format",
                    "paste-format",
                    "link",
                ] {
                    enable(&window, name, can_format);
                }
                enable(&window, "paint-format", can_format || view.painting());
                set_state(&window, "paint-format", view.painting());
                let font = style.as_ref().and_then(|s| view.font_name(s));
                bar_controls.refresh(&Shown {
                    has_doc: may_change,
                    style: style.as_ref(),
                    font: font.as_deref(),
                    warning: view.font_warning().as_deref(),
                    picture: view.picture_selected(),
                    objects: view.object_mode(),
                    shape,
                });
                if let Some(s) = &style {
                    set_state(&window, "bold", s.bold);
                    set_state(&window, "italic", s.italic);
                    set_state(&window, "underline", s.underline);
                    set_state(&window, "strikethrough", s.strikethrough);
                    set_state(&window, "superscript", s.script == TextScript::Superscript);
                    set_state(&window, "subscript", s.script == TextScript::Subscript);
                    set_state(&window, "bullet-list", s.bullet_list);
                    set_state(&window, "numbered-list", s.numbered_list);
                    if let Some(action) = window
                        .lookup_action("align")
                        .and_downcast::<gio::SimpleAction>()
                    {
                        let name = match s.align {
                            Some(TextAlign::Left) => "left",
                            Some(TextAlign::Center) => "center",
                            Some(TextAlign::Right) => "right",
                            Some(TextAlign::Justify) => "justify",
                            None => "",
                        };
                        action.set_state(&name.to_variant());
                    }
                } else {
                    for name in [
                        "bold",
                        "italic",
                        "underline",
                        "strikethrough",
                        "superscript",
                        "subscript",
                        "bullet-list",
                        "numbered-list",
                    ] {
                        set_state(&window, name, false);
                    }
                    if let Some(action) = window
                        .lookup_action("align")
                        .and_downcast::<gio::SimpleAction>()
                    {
                        action.set_state(&"".to_variant());
                    }
                }
                if in_reader {
                    opener_for_change.update_title(view.is_dirty());
                }
            }
        });
        // One notice at a time: a new one takes the place of the one shown, and the same one
        // again is not shown twice. The overlay shows its toasts one after another, five
        // seconds each, so a refusal met by every key typed stood in the window for many
        // minutes and its close button only brought the next copy.
        let shown: Rc<RefCell<Option<(String, adw::Toast)>>> = Rc::default();
        this.view.connect_error(move |message, undo| {
            if shown
                .borrow()
                .as_ref()
                .is_some_and(|(text, _)| text == message)
            {
                return;
            }
            let old = shown.take();
            if let Some((_, toast)) = old {
                toast.dismiss();
            }
            let toast = adw::Toast::new(message);
            if undo {
                toast.set_button_label(Some("Undo"));
                toast.set_action_name(Some("win.undo"));
                toast.set_priority(adw::ToastPriority::High);
                // It stays until closed or followed by another notice: missed, the change it
                // offers to undo (the text of many pages) went unseen.
                toast.set_timeout(0);
            }
            let gone = Rc::downgrade(&shown);
            toast.connect_dismissed(move |toast| {
                if let Some(shown) = gone.upgrade() {
                    let mut shown = shown.borrow_mut();
                    if shown.as_ref().is_some_and(|(_, t)| t == toast) {
                        *shown = None;
                    }
                }
            });
            shown.replace(Some((message.to_owned(), toast.clone())));
            toasts.add_toast(toast);
        });
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Files given on the command line, or handed over by a second start of Redsnout Editor (a double
    /// click in the file manager while Redsnout Editor is open): they join the library and the last one
    /// is opened. When the document being read has changes that are not saved, it first asks
    /// whether to save them, as closing does: such a file was dropped without a word.
    pub fn open_files(&self, files: &[gio::File]) {
        let paths: Vec<PathBuf> = files.iter().filter_map(|f| f.path()).collect();
        let Some(path) = paths.last().cloned() else {
            return;
        };
        self.library.add(paths);
        if self.in_reader() {
            self.view.finish_typing();
            if self.view.is_dirty() {
                self.confirm_unsaved("Save changes before opening another document?", move |w| {
                    w.open_now(&path);
                });
                return;
            }
        }
        self.open_now(&path);
    }

    /// Opens the document at `path` in the reader, the one being read left as it is.
    fn open_now(&self, path: &Path) {
        if let Some(left) = self.opener.leave() {
            self.library.redraw_cover(&left);
        }
        self.opener.open(path);
    }

    /// Add picture: asks for an image file and places it on the current page.
    fn choose_picture(&self) {
        if !self.in_reader() || !self.view.has_document() {
            return;
        }
        let view = self.view.clone();
        open_picture(&self.window, "Add picture", move |name, bytes| {
            view.add_picture(name, bytes);
        });
    }

    /// Opens or closes the Organize Pages view. The tools that work on what is on a page are
    /// put away for it.
    fn organize(&self, on: bool) {
        if on {
            self.view.set_object_mode(false);
            self.view.set_add_text_mode(false);
        }
        self.ui.set_organizing(on);
        let on = self.ui.organizing();
        set_state(&self.window, "organize", on);
        for name in [
            "add-text-box",
            "select-objects",
            "add-picture",
            "insert-shape",
            "spelling",
            "panel",
        ] {
            enable(&self.window, name, !on);
        }
    }

    fn in_reader(&self) -> bool {
        self.nav.visible_page().as_ref() == Some(&self.reader)
    }

    /// Opens a new blank PDF, ready to type into.
    fn create_document(&self, spec: &NewDocSpec) {
        match spec.create_session() {
            Ok((session, id)) => self.opener.open_new(spec, session, id),
            Err(e) => self.view.notify(&format!("Could not create document: {e}")),
        }
    }

    /// Asks about unsaved changes if there are any, then goes on with `create`: a blank page at
    /// once (Ctrl+N), or the dialog for another page size first.
    fn new_document(&self, create: impl FnOnce(Window) + 'static) {
        if self.in_reader() {
            self.view.finish_typing();
            if self.view.is_dirty() {
                self.confirm_unsaved("Save changes before creating a new document?", move |w| {
                    create(w);
                });
                return;
            }
        }
        create(self.clone());
    }

    /// Saves the current document; if it is a new unsaved document, opens the Save As dialog.
    /// Calls `after` once saving succeeds (used by Close / Back / New Document prompts).
    fn save_current(&self, after: Option<Box<dyn FnOnce(Window)>>) {
        if !self.in_reader() || !self.view.has_document() {
            return;
        }
        if self.view.has_path() {
            self.view.save();
            if !self.view.is_dirty() {
                self.opener.update_title(false);
                if let Some(f) = after {
                    f(self.clone());
                }
            }
        } else {
            self.choose_save_as(after);
        }
    }

    /// Opens the Save As file dialog (defaulting to `Untitled.pdf` or current filename), saves
    /// the PDF, updates the window title & current path, and adds the saved file to the Library.
    fn choose_save_as(&self, after: Option<Box<dyn FnOnce(Window)>>) {
        if !self.in_reader() || !self.view.has_document() {
            return;
        }
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF Documents"));
        filter.add_mime_type("application/pdf");
        filter.add_pattern("*.pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let current = self
            .opener
            .current
            .borrow()
            .as_ref()
            .map(|(p, _)| p.clone());
        let initial_name = current
            .as_ref()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "Untitled.pdf".to_owned());
        // The dialog opens where the document is; a new one goes to the Documents folder
        // (the home folder where there is none), not to the folder Redsnout Editor was started from.
        let folder = current
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|d| d.is_dir())
            .or_else(|| glib::user_special_dir(glib::UserDirectory::Documents))
            .filter(|d| d.is_dir())
            .unwrap_or_else(glib::home_dir);
        let dialog = gtk::FileDialog::builder()
            .title("Save As")
            .modal(true)
            .initial_folder(&gio::File::for_path(&folder))
            .initial_name(&initial_name)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let me = self.clone();
        let after = RefCell::new(after);
        dialog.save(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                let Ok(file) = result else { return };
                let Some(mut path) = file.path() else { return };
                if path.extension().is_none() {
                    path.set_extension("pdf");
                }
                if me.view.save_as(&path) {
                    me.opener.set_saved_path(&path);
                    me.library.add([path.clone()]);
                    me.library.redraw_cover(&path);
                    if let Some(f) = after.borrow_mut().take() {
                        f(me.clone());
                    }
                }
            },
        );
    }

    /// Shows the standard Save / Discard / Cancel dialog for unsaved changes, running `on_done`
    /// only after saving succeeds or the user clicks Discard.
    fn confirm_unsaved(&self, heading: &str, on_done: impl FnOnce(Window) + 'static) {
        let dialog = adw::AlertDialog::new(Some(heading), None);
        dialog.add_responses(&[
            ("cancel", "Cancel"),
            ("discard", "Discard"),
            ("save", "Save"),
        ]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let me = self.clone();
        let on_done = RefCell::new(Some(on_done));
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| match response.as_str() {
                "save" => {
                    if let Some(f) = on_done.borrow_mut().take() {
                        me.save_current(Some(Box::new(f)));
                    }
                }
                "discard" => {
                    if let Some(f) = on_done.borrow_mut().take() {
                        f(me.clone());
                    }
                }
                _ => {}
            },
        );
    }

    /// Back to the library. With unsaved changes it asks first: save, discard or stay.
    /// Asks for a PDF and opens it in place of the document being read.
    fn choose_and_open(&self) {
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
        let me = self.clone();
        dialog.open(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Ok(file) = result {
                    me.open_files(&[file]);
                }
            },
        );
    }

    fn go_back(&self) {
        if !self.in_reader() {
            return;
        }
        if self.ui.organizing() {
            self.organize(false);
            return;
        }
        self.view.finish_typing();
        if !self.view.is_dirty() {
            self.nav.pop();
            return;
        }
        self.confirm_unsaved("Save changes?", |me| {
            me.nav.pop();
        });
    }
}

/// Callback that synchronizes the spacing/spelling popover widgets from the active text style.
type StyleSync = Rc<dyn Fn(Option<&ActiveStyle>)>;

/// Controls inside the formatting row that update from `PageView::active_style()`.
struct FormatBar {
    row: adw::WrapBox,
    objects: Rc<ObjectBar>,
    font_button: gtk::MenuButton,
    font_label: gtk::Label,
    size_entry: gtk::Entry,
    size_typing: Rc<Cell<bool>>,
    color: ColorButton,
    /// The tools for selected shapes: the colour of their line and of their inside.
    shape_line: ColorButton,
    shape_fill: ColorButton,
    align: gtk::MenuButton,
    spacing: gtk::MenuButton,
    spacing_sync: StyleSync,
    more_button: gtk::MenuButton,
    more_sync: StyleSync,
    font_warning: FontWarning,
    /// The place after the zoom: the letters' tools (font, size, bold, italic, underline,
    /// colour), the tools for a selected picture or nothing (while objects are selected). It is
    /// as wide as the widest of them, so the buttons after it stand still when one replaces
    /// another.
    tools_stack: gtk::Stack,
    /// The tools for paragraphs. They make room while a picture is selected or objects are.
    paragraph_tools: Vec<gtk::Widget>,
    /// The tools for objects, while the object tool is on.
    object_tools: Vec<gtk::Widget>,
}

/// What the formatting row shows of the page view.
struct Shown<'a> {
    has_doc: bool,
    style: Option<&'a ActiveStyle>,
    font: Option<&'a str>,
    warning: Option<&'a str>,
    picture: bool,
    objects: bool,
    shape: Option<ShapeInfo>,
}

impl FormatBar {
    fn refresh(&self, shown: &Shown) {
        let style = shown.style;
        let can_format = style.is_some();
        self.tools_stack
            .set_visible_child_name(match (shown.picture, shown.objects) {
                (true, _) => "picture",
                (false, true) if shown.shape.is_some() => "shape",
                (false, true) => "none",
                (false, false) => "text",
            });
        for (tools, on) in [
            (&self.paragraph_tools, !shown.picture && !shown.objects),
            (&self.object_tools, shown.objects),
        ] {
            for widget in tools {
                widget.set_visible(on);
            }
        }
        self.font_button.set_sensitive(shown.has_doc);
        self.font_label.set_label(shown.font.unwrap_or("Font"));
        self.font_button.set_tooltip_text(Some(
            &shown
                .font
                .map_or_else(|| "Font".to_owned(), |name| format!("Font: {name}")),
        ));
        self.more_button.set_sensitive(shown.has_doc);
        self.color.button.set_sensitive(can_format);
        self.color.set(style.map_or([0.0; 3], |s| s.color));
        if let Some(shape) = shown.shape {
            self.shape_line.set_shown(shape.line);
            self.shape_fill.set_shown(shape.fill);
            self.shape_fill.button.set_sensitive(!shape.only_lines);
        }
        self.align.set_sensitive(can_format);
        self.align
            .set_icon_name(align_icon(style.and_then(|s| s.align)));
        self.spacing.set_sensitive(can_format);
        (self.spacing_sync)(style);
        self.size_entry.set_sensitive(can_format);
        if !self.size_typing.get() {
            match style {
                Some(s) => self.size_entry.set_text(&format_size(s.size)),
                None => self.size_entry.set_text(""),
            }
        }
        (self.more_sync)(style);
        self.font_warning.set(shown.warning);
    }
}

/// The font size typed in the size box, in points, brought within the sizes text can have;
/// `None` when it is no number. A comma may stand for the decimal point.
fn typed_size(text: &str) -> Option<f64> {
    let size = text.trim().replace(',', ".").parse::<f64>().ok()?;
    size.is_finite()
        .then(|| size.clamp(crate::editing::MIN_SIZE, crate::editing::MAX_SIZE))
}

fn format_size(size: f64) -> String {
    let rounded = (size * 10.0).round() / 10.0;
    if (rounded.fract()).abs() < 0.05 {
        format!("{}", rounded.round() as i32)
    } else {
        format!("{rounded:.1}")
    }
}

/// The icon of an alignment; left is also what text without one of its own has.
fn align_icon(align: Option<TextAlign>) -> &'static str {
    match align {
        Some(TextAlign::Center) => "format-justify-center-symbolic",
        Some(TextAlign::Right) => "format-justify-right-symbolic",
        Some(TextAlign::Justify) => "format-justify-fill-symbolic",
        Some(TextAlign::Left) | None => "format-justify-left-symbolic",
    }
}

/// A button for a colour (of the text, of a shape's line or inside): a picture over a line in
/// that colour.
struct ColorButton {
    button: gtk::MenuButton,
    line: gtk::DrawingArea,
    /// `None`: no colour, only the line's edge is drawn.
    color: Rc<Cell<Option<[f64; 3]>>>,
}

impl ColorButton {
    fn new(popover: &gtk::Popover, icon: &str, label: &str) -> Self {
        let color = Rc::new(Cell::new(Some([0.0; 3])));
        let line = gtk::DrawingArea::builder()
            .content_width(16)
            .content_height(3)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .build();
        let shown = color.clone();
        line.set_draw_func(move |area, cr, width, height| {
            let (w, h) = (f64::from(width), f64::from(height));
            if let Some([r, g, b]) = shown.get() {
                cr.set_source_rgb(r, g, b);
                let _ = cr.paint();
            }
            // A thin edge, so that black shows on a dark window and white on a light one.
            let edge = area.color();
            cr.set_source_rgba(
                edge.red().into(),
                edge.green().into(),
                edge.blue().into(),
                0.4,
            );
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, w - 1.0, h - 1.0);
            let _ = cr.stroke();
        });
        let picture = gtk::Image::from_icon_name(icon);
        let face = gtk::Overlay::builder()
            .child(&picture)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        face.add_overlay(&line);
        let button = gtk::MenuButton::builder()
            .child(&face)
            .has_frame(false)
            .tooltip_text(label)
            .popover(popover)
            .build();
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        Self {
            button,
            line,
            color,
        }
    }

    fn set(&self, color: [f64; 3]) {
        self.set_shown(Some(color));
    }

    fn set_shown(&self, color: Option<[f64; 3]>) {
        if self.color.replace(color) != color {
            self.line.queue_draw();
        }
    }
}

/// The button that opens the choice of shapes to draw.
fn shape_button(window: &adw::ApplicationWindow) -> gtk::MenuButton {
    let choices = gtk::Box::builder().spacing(6).build();
    let popover = gtk::Popover::builder().child(&choices).build();
    for (icon, label, shape) in [
        ("redsnout-shape-rect-symbolic", "Rectangle", "rect"),
        ("redsnout-shape-ellipse-symbolic", "Ellipse", "ellipse"),
        ("redsnout-shape-line-symbolic", "Line", "line"),
    ] {
        let button = icon_button(icon, label, "win.insert-shape");
        button.set_action_target_value(Some(&shape.to_variant()));
        button.add_css_class("flat");
        let menu = popover.clone();
        button.connect_clicked(move |_| menu.popdown());
        choices.append(&button);
    }
    let button = gtk::MenuButton::builder()
        .icon_name("redsnout-shapes-symbolic")
        .tooltip_text("Insert shape")
        .has_frame(false)
        .popover(&popover)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Insert shape")]);
    if let Some(action) = window.lookup_action("insert-shape") {
        action
            .bind_property("enabled", &button, "sensitive")
            .sync_create()
            .build();
    }
    button
}

/// The button with the widths a shape's line can have.
fn shape_width_button() -> gtk::MenuButton {
    let menu = gio::Menu::new();
    for (label, width) in SHAPE_WIDTHS {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.shape-width"), Some(&width.to_variant()));
        menu.append_item(&item);
    }
    let button = gtk::MenuButton::builder()
        .icon_name("redsnout-line-width-symbolic")
        .tooltip_text("Line width")
        .has_frame(false)
        .menu_model(&menu)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Line width")]);
    button
}

const SHAPE_WIDTHS: [(&str, &str); 6] = [
    ("None", "0"),
    ("0.5 pt", "0.5"),
    ("1 pt", "1"),
    ("2 pt", "2"),
    ("3 pt", "3"),
    ("5 pt", "5"),
];

/// The width menu marks the selected shape's width, when it is one of its own.
fn set_width_state(window: &adw::ApplicationWindow, width: Option<f64>) {
    let marked = width
        .and_then(|w| {
            SHAPE_WIDTHS
                .iter()
                .find(|(_, v)| v.parse().is_ok_and(|v: f64| (v - w).abs() < 0.01))
        })
        .map_or("", |(_, v)| v);
    if let Some(action) = window
        .lookup_action("shape-width")
        .and_downcast::<gio::SimpleAction>()
    {
        action.set_state(&marked.to_variant());
    }
}

/// The Alignment button: its icon is the alignment of the text, its popover has the four.
fn align_button() -> gtk::MenuButton {
    let choices = gtk::Box::builder().spacing(6).build();
    let popover = gtk::Popover::builder().child(&choices).build();
    for (label, mode, align) in [
        ("Align left (Ctrl+L)", "left", TextAlign::Left),
        ("Align center (Ctrl+E)", "center", TextAlign::Center),
        ("Align right (Ctrl+R)", "right", TextAlign::Right),
        ("Justify (Ctrl+J)", "justify", TextAlign::Justify),
    ] {
        let button = toggle_button(align_icon(Some(align)), label, "win.align");
        button.set_action_target_value(Some(&mode.to_variant()));
        button.set_focus_on_click(false);
        button.add_css_class("flat");
        let popover = popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
        choices.append(&button);
    }
    let button = gtk::MenuButton::builder()
        .icon_name(align_icon(None))
        .always_show_arrow(true)
        .tooltip_text("Alignment")
        .popover(&popover)
        .sensitive(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Alignment")]);
    button
}

/// A row with a number that formats the text as it changes, except while `syncing` is set:
/// the number is then being filled in from the text.
fn format_spin(
    view: &Rc<PageView>,
    syncing: &Rc<Cell<bool>>,
    title: &str,
    (low, high, step): (f64, f64, f64),
    digits: u32,
    change: fn(f64) -> FormatChange,
) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(low, high, step);
    row.set_title(title);
    row.set_digits(digits);
    let v = view.clone();
    let sync = syncing.clone();
    row.connect_value_notify(move |row| {
        if !sync.get() {
            v.format_keeping_focus(change(row.value()));
        }
    });
    row
}

/// The Line Spacing button, with the space between lines and after the paragraph.
fn spacing_button(view: &Rc<PageView>) -> (gtk::MenuButton, StyleSync) {
    let syncing = Rc::new(Cell::new(true));
    let lines = format_spin(
        view,
        &syncing,
        "Line spacing",
        (0.5, 4.0, 0.05),
        2,
        FormatChange::LineSpacing,
    );
    lines.set_value(1.2);
    let after = format_spin(
        view,
        &syncing,
        "Space after paragraph",
        (0.0, 200.0, 1.0),
        1,
        FormatChange::SpaceAfter,
    );
    syncing.set(false);
    let group = settings_group(&[lines.clone().upcast(), after.clone().upcast()]);
    group.set_width_request(320);
    let popover = gtk::Popover::builder().child(&group).build();
    let button = gtk::MenuButton::builder()
        .icon_name("redsnout-line-spacing-symbolic")
        .always_show_arrow(true)
        .tooltip_text("Line spacing")
        .popover(&popover)
        .sensitive(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Line spacing")]);
    let sync: StyleSync = Rc::new(move |style| {
        let Some(s) = style else { return };
        syncing.set(true);
        lines.set_value(s.line_spacing.unwrap_or(1.2));
        after.set_value(s.space_after);
        syncing.set(false);
    });
    (button, sync)
}

/// The formatting row under the header bar, in the order of Google Docs' toolbar: Undo, Redo,
/// Check Spelling; Zoom; Font; Font Size; Bold, Italic, Underline, Colour; Add Text Box, Add
/// Picture, Select Objects; Alignment, Line Spacing, Lists, Indents, More Formatting. The
/// tools for a picture or for objects take the place of those for text while one is selected.
fn format_row(
    window: &adw::ApplicationWindow,
    [picker, line_picker, fill_picker]: [&Rc<ColorPicker>; 3],
    view: &Rc<PageView>,
    settings: &Rc<RefCell<Settings>>,
    zoom_button: &gtk::MenuButton,
) -> FormatBar {
    let [undo, redo] = reader::undo_buttons();
    let spelling = icon_button(
        "tools-check-spelling-symbolic",
        "Check spelling",
        "win.spelling",
    );
    let paint = toggle_button(
        "redsnout-format-paint-symbolic",
        "Copy formatting (Ctrl+Alt+C, then Ctrl+Alt+V)",
        "win.paint-format",
    );

    // 1. Font chooser popover (Keep source font, Helvetica/Times/Courier, page fonts,
    //    Load Font .ttf/.otf, Document Fonts...).
    let (font_button, font_label) = build_font_menu(window, view);

    // 2. Font size: Smaller, typed numeric Entry (e.g. 11.5 / 14 / 24), Larger.
    let smaller = icon_button("value-decrease-symbolic", "Smaller text", "win.smaller");
    let larger = icon_button("value-increase-symbolic", "Larger text", "win.larger");
    let size_entry = gtk::Entry::builder()
        .width_chars(4)
        .max_width_chars(4)
        .xalign(0.5)
        .valign(gtk::Align::Center)
        .tooltip_text("Font size (pt)")
        .css_classes(["numeric"])
        .sensitive(false)
        .build();
    size_entry.update_property(&[gtk::accessible::Property::Label("Font size in points")]);
    let size_typing = Rc::new(Cell::new(false));
    {
        let typing = size_typing.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter(move |_| typing.set(true));
        let typing_leave = size_typing.clone();
        let v_leave = view.clone();
        focus.connect_leave(move |ctrl| {
            typing_leave.set(false);
            if let Some(entry) = ctrl.widget().and_downcast::<gtk::Entry>() {
                match v_leave.active_style() {
                    Some(s) => entry.set_text(&format_size(s.size)),
                    None => entry.set_text(""),
                }
            }
        });
        size_entry.add_controller(focus);

        let v_act = view.clone();
        let typing_act = size_typing.clone();
        // A size outside 1 to 500 points is taken as the nearest of the two; anything that is
        // no number puts the size back. Either way the keys go back to the text: a refused
        // size stayed in the box as typed, looking as if it were the text's.
        size_entry.connect_activate(move |entry| {
            typing_act.set(false);
            match typed_size(&entry.text()) {
                Some(size) => {
                    entry.set_text(&format_size(size));
                    v_act.format(FormatChange::FontSize(size));
                }
                None => match v_act.active_style() {
                    Some(s) => entry.set_text(&format_size(s.size)),
                    None => entry.set_text(""),
                },
            }
            v_act.focus_editor();
        });

        let keys = gtk::EventControllerKey::new();
        let v_esc = view.clone();
        let typing_esc = size_typing.clone();
        keys.connect_key_pressed(move |ctrl, key, _, _| {
            if key == gdk::Key::Escape {
                typing_esc.set(false);
                if let Some(entry) = ctrl.widget().and_downcast::<gtk::Entry>() {
                    match v_esc.active_style() {
                        Some(s) => entry.set_text(&format_size(s.size)),
                        None => entry.set_text(""),
                    }
                }
                v_esc.focus_editor();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        size_entry.add_controller(keys);
    }

    // 3. Bold, Italic, Underline, Text Colour.
    let bold = toggle_button("format-text-bold-symbolic", "Bold (Ctrl+B)", "win.bold");
    let italic = toggle_button(
        "format-text-italic-symbolic",
        "Italic (Ctrl+I)",
        "win.italic",
    );
    let underline = toggle_button(
        "format-text-underline-symbolic",
        "Underline (Ctrl+U)",
        "win.underline",
    );
    let color = ColorButton::new(
        &picker.popover,
        "redsnout-text-color-symbolic",
        "Text colour",
    );
    color.button.set_sensitive(false);
    let shape_line = ColorButton::new(
        &line_picker.popover,
        "document-edit-symbolic",
        "Line colour",
    );
    let shape_fill = ColorButton::new(
        &fill_picker.popover,
        "redsnout-shape-fill-symbolic",
        "Fill colour",
    );
    let shape_width = shape_width_button();
    let insert_shape = shape_button(window);

    // 4. Alignment and line spacing.
    let align = align_button();
    let (spacing, spacing_sync) = spacing_button(view);

    // 5. Bullet & numbered lists, indents.
    let bullet_list = toggle_button(
        "view-list-bullet-symbolic",
        "Bulleted list",
        "win.bullet-list",
    );
    let numbered_list = toggle_button(
        "view-list-ordered-symbolic",
        "Numbered list",
        "win.numbered-list",
    );

    let outdent = icon_button(
        "format-indent-less-symbolic",
        "Decrease indent (Ctrl+Shift+M)",
        "win.outdent",
    );
    let indent = icon_button(
        "format-indent-more-symbolic",
        "Increase indent (Ctrl+M)",
        "win.indent",
    );

    // 6. More formatting popover.
    let (more_button, more_sync) = build_more_text_menu(window, view, settings);

    // 7. Add Text Box + Picture tools.
    let add_text_box = toggle_button("insert-text-symbolic", "Add text box", "win.add-text-box");
    let link = icon_button("redsnout-link-symbolic", "Insert link (Ctrl+K)", "win.link");
    let add_picture = icon_button(
        "redsnout-picture-add-symbolic",
        "Add picture",
        "win.add-picture",
    );
    let remove_picture = icon_button(
        "redsnout-picture-remove-symbolic",
        "Remove picture",
        "win.remove-picture",
    );

    // How the selected picture sits with the text: one of the three is pressed.
    let wrap = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .css_classes(["linked"])
        .build();
    for (icon, label, mode) in [
        ("redsnout-picture-front-symbolic", "Bring to Front", "front"),
        (
            "redsnout-picture-text-below-symbolic",
            "Move Text Below",
            "below",
        ),
        (
            "redsnout-picture-text-around-symbolic",
            "Wrap Text Around",
            "around",
        ),
    ] {
        let button = toggle_button(icon, label, "win.picture-wrap");
        button.set_action_target_value(Some(&mode.to_variant()));
        button.set_focus_on_click(false);
        wrap.append(&button);
    }

    let font_warning = FontWarning::new();
    let objects = objectbar::build(window, view);
    let [select_objects, arrange_objects, object_actions] = &objects.buttons;
    // One row while the window is wide enough for it; what does not fit goes on a second one.
    let row = adw::WrapBox::builder()
        .child_spacing(ROW_SPACING)
        .line_spacing(4)
        .css_classes(["toolbar"])
        .build();

    let line = || gtk::Separator::new(gtk::Orientation::Vertical).upcast::<gtk::Widget>();
    let always = [
        undo.upcast::<gtk::Widget>(),
        redo.upcast(),
        spelling.upcast(),
        paint.upcast(),
        line(),
        zoom_button.clone().upcast(),
        line(),
    ];
    let letters = [
        font_button.clone().upcast::<gtk::Widget>(),
        line(),
        smaller.upcast(),
        size_entry.clone().upcast(),
        larger.upcast(),
        line(),
        bold.upcast(),
        italic.upcast(),
        underline.upcast(),
        color.button.clone().upcast(),
        line(),
    ];
    let insert = [
        add_text_box.upcast::<gtk::Widget>(),
        link.upcast(),
        add_picture.upcast(),
        insert_shape.upcast(),
        select_objects.clone(),
        line(),
    ];
    let paragraphs = [
        align.clone().upcast::<gtk::Widget>(),
        spacing.clone().upcast(),
        bullet_list.upcast(),
        numbered_list.upcast(),
        outdent.upcast(),
        indent.clone().upcast(),
        more_button.clone().upcast(),
    ];
    let indent_widget = indent;
    let picture_tools = vec![remove_picture.upcast::<gtk::Widget>(), wrap.upcast()];
    let object_tools = vec![arrange_objects.clone(), object_actions.clone()];
    let shape_tools = [
        shape_line.button.clone().upcast::<gtk::Widget>(),
        shape_width.clone().upcast(),
        shape_fill.button.clone().upcast(),
    ];
    // The letters' tools and the picture tools share one place, as wide as the wider.
    let tools_stack = gtk::Stack::new();
    // These wrap too: in a window 360 pixels wide the letters' tools were wider than the
    // window, and the colour button was cut off.
    let letters_box = adw::WrapBox::builder()
        .child_spacing(ROW_SPACING)
        .line_spacing(4)
        .build();
    let picture_box = adw::WrapBox::builder()
        .child_spacing(ROW_SPACING)
        .line_spacing(4)
        .halign(gtk::Align::Start)
        .build();
    tools_stack.add_named(&letters_box, Some("text"));
    tools_stack.add_named(&picture_box, Some("picture"));
    let shape_box = adw::WrapBox::builder()
        .child_spacing(ROW_SPACING)
        .line_spacing(4)
        .halign(gtk::Align::Start)
        .build();
    tools_stack.add_named(&shape_box, Some("shape"));
    tools_stack.add_named(
        &gtk::Box::new(gtk::Orientation::Horizontal, 0),
        Some("none"),
    );
    for widget in always
        .iter()
        .chain(&letters)
        .chain(&insert)
        .chain(&paragraphs)
        .chain(&picture_tools)
        .chain(&object_tools)
        .chain(&shape_tools)
        .chain([font_warning.button.upcast_ref()])
    {
        // Clicking any button leaves the keyboard with the text being edited (size_entry accepts
        // focus intentionally and hands it back on Enter/Escape).
        if widget != size_entry.upcast_ref::<gtk::Widget>() {
            widget.set_focus_on_click(false);
        }
    }
    for widget in &always {
        row.append(widget);
    }
    row.append(&tools_stack);
    for widget in &letters {
        letters_box.append(widget);
    }
    for widget in &picture_tools {
        picture_box.append(widget);
    }
    picture_box.append(&line());
    for widget in &shape_tools {
        shape_box.append(widget);
    }
    shape_box.append(&line());
    for button in [&shape_line.button, &shape_width, &shape_fill.button] {
        let v = view.clone();
        button.connect_active_notify(move |button| {
            if !button.is_active() {
                let v = v.clone();
                glib::idle_add_local_once(move || v.focus_objects());
            }
        });
    }
    // The More button goes to a second row only with the button before it: it stood there
    // alone when it was the one thing that did not fit.
    let last = gtk::Box::builder().spacing(ROW_SPACING).build();
    for widget in insert
        .iter()
        .chain(&paragraphs)
        .chain(&object_tools)
        .chain([font_warning.button.upcast_ref()])
    {
        if widget == indent_widget.upcast_ref::<gtk::Widget>()
            || widget == more_button.upcast_ref::<gtk::Widget>()
        {
            if last.parent().is_none() {
                row.append(&last);
            }
            last.append(widget);
        } else {
            row.append(widget);
        }
    }
    // A menu that closes gives the keys back to the page, where typing goes on.
    for button in [
        zoom_button,
        &font_button,
        &color.button,
        &align,
        &spacing,
        &more_button,
    ] {
        let v = view.clone();
        button.connect_active_notify(move |button| {
            if !button.is_active() {
                let v = v.clone();
                glib::idle_add_local_once(move || v.focus_editor());
            }
        });
    }
    let paragraph_tools = paragraphs.into_iter().collect();
    FormatBar {
        row,
        objects,
        font_button,
        font_label,
        size_entry,
        size_typing,
        color,
        shape_line,
        shape_fill,
        align,
        spacing,
        spacing_sync,
        more_button,
        more_sync,
        font_warning,
        tools_stack,
        paragraph_tools,
        object_tools,
    }
}

/// Builds the Font chooser `MenuButton`: source font, standard fonts, page
/// fonts from `text_editor_fonts`, Load Font (`.ttf`/`.otf`), and Document Fonts dialog.
///
/// The button shows the font's name; the label with it is given too.
fn build_font_menu(
    window: &adw::ApplicationWindow,
    view: &Rc<PageView>,
) -> (gtk::MenuButton, gtk::Label) {
    let list_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .child(&list_box)
        .build();
    let popover = gtk::Popover::builder().child(&scroller).build();
    // Always the same width, so that the row does not move when the font changes. Seven
    // letters wide (the whole name is in the tooltip): at ten the formatting row did not fit
    // a window 1000 pixels wide, and its last button stood alone on a second row.
    let name = gtk::Label::builder()
        .label("Font")
        .width_chars(FONT_NAME_CHARS)
        .max_width_chars(FONT_NAME_CHARS)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let button = gtk::MenuButton::builder()
        .child(&name)
        .always_show_arrow(true)
        .tooltip_text("Font")
        .popover(&popover)
        .sensitive(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Font")]);

    let weak_win = window.downgrade();
    let weak_view = Rc::downgrade(view);
    let box_ref = list_box.clone();
    popover.connect_show(move |pop| {
        while let Some(child) = box_ref.first_child() {
            box_ref.remove(&child);
        }
        let (Some(win), Some(view)) = (weak_win.upgrade(), weak_view.upgrade()) else {
            return;
        };
        let active = view.active_style();
        let can_format = active.is_some();

        let make_row = |label: &str, checked: bool, sensitive: bool| {
            let h = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .build();
            let text = gtk::Label::builder()
                .label(label)
                .xalign(0.0)
                .hexpand(true)
                .build();
            h.append(&text);
            if checked {
                h.append(&gtk::Image::from_icon_name("object-select-symbolic"));
            }
            gtk::Button::builder()
                .child(&h)
                .css_classes(["flat"])
                .sensitive(sensitive)
                .focus_on_click(false)
                .build()
        };

        // Keep source font
        let keep_checked = active
            .as_ref()
            .is_some_and(|s| s.family.is_none() && s.resource.is_none());
        // While the text is in its own font, the row names it, as the box does: a tick at
        // "Keep source font" beside a box saying "Times New Roman" read as two answers.
        let source = keep_checked
            .then(|| active.as_ref().and_then(|s| view.font_name(s)))
            .flatten();
        let keep_label = source.map_or_else(
            || "Keep source font".to_owned(),
            |name| format!("Source font: {name}"),
        );
        let keep_btn = make_row(&keep_label, keep_checked, can_format);
        {
            let v = view.clone();
            let p = pop.clone();
            keep_btn.connect_clicked(move |_| {
                p.popdown();
                v.format(FormatChange::FontFamily(None));
            });
        }
        box_ref.append(&keep_btn);

        // Standard PDF fonts
        for fam in [
            FontFamily::Helvetica,
            FontFamily::Times,
            FontFamily::Courier,
        ] {
            let checked = active
                .as_ref()
                .is_some_and(|s| s.family == Some(fam) && s.resource.is_none());
            let btn = make_row(fam.label(), checked, can_format);
            let v = view.clone();
            let p = pop.clone();
            btn.connect_clicked(move |_| {
                p.popdown();
                v.format(FormatChange::FontFamily(Some(fam)));
            });
            box_ref.append(&btn);
        }

        // Page/document embedded fonts
        let page_fonts = view.page_fonts();
        if !page_fonts.is_empty() {
            box_ref.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let heading = gtk::Label::builder()
                .label("Page Fonts")
                .css_classes(["caption", "dim-label"])
                .xalign(0.0)
                .margin_start(8)
                .margin_top(4)
                .margin_bottom(2)
                .build();
            box_ref.append(&heading);
            for (resource, face) in page_fonts {
                let checked = active
                    .as_ref()
                    .is_some_and(|s| s.resource.as_deref() == Some(resource.as_str()));
                let display = if face.is_empty() {
                    resource.clone()
                } else {
                    face
                };
                let btn = make_row(&display, checked, can_format);
                let v = view.clone();
                let p = pop.clone();
                let res = resource;
                btn.connect_clicked(move |_| {
                    p.popdown();
                    v.format(FormatChange::FontResource(res.clone()));
                });
                box_ref.append(&btn);
            }
        }

        box_ref.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        // Load Font (.ttf / .otf)...
        let load_btn = make_row("Load Font (.ttf/.otf)…", false, true);
        {
            let v = view.clone();
            let w = win.clone();
            let p = pop.clone();
            load_btn.connect_clicked(move |_| {
                p.popdown();
                choose_and_register_font(&w, &v);
            });
        }
        box_ref.append(&load_btn);

        // Document Fonts...
        let list_btn = make_row("Document Fonts…", false, true);
        {
            let v = view.clone();
            let w = win.clone();
            let p = pop.clone();
            list_btn.connect_clicked(move |_| {
                p.popdown();
                show_document_fonts_dialog(&w, &v);
            });
        }
        box_ref.append(&list_btn);
    });
    (button, name)
}

/// Opens a file dialog to load a `.ttf`/`.otf` font file and embeds it into the current page.
fn choose_and_register_font(window: &adw::ApplicationWindow, view: &Rc<PageView>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Font Files (TTF / OTF)"));
    filter.add_mime_type("font/ttf");
    filter.add_mime_type("font/otf");
    filter.add_pattern("*.ttf");
    filter.add_pattern("*.otf");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title("Load Font")
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    let v = view.clone();
    dialog.open(Some(window), None::<&gio::Cancellable>, move |result| {
        let Ok(file) = result else { return };
        let Some(path) = file.path() else { return };
        match std::fs::read(&path) {
            Ok(bytes) => match v.register_font(bytes) {
                Ok(name) => v.notify(&format!("Loaded font {name}")),
                Err(e) => v.notify(&format!("Could not load font: {e}")),
            },
            Err(e) => v.notify(&format!("Could not read {}: {e}", path.display())),
        }
    });
}

/// Shows a Libadwaita dialog listing all fonts in the document (`Document::info.fonts`).
fn show_document_fonts_dialog(window: &adw::ApplicationWindow, view: &PageView) {
    let fonts = view.document_fonts();
    let group = adw::PreferencesGroup::builder()
        .title(if fonts.is_empty() {
            "No fonts found in document"
        } else {
            "Fonts in Document"
        })
        .build();

    for f in &fonts {
        let embed = match (f.embedded, f.subset) {
            (true, true) => "Embedded subset",
            (true, false) => "Embedded",
            (false, _) => "Not embedded",
        };
        let mut parts = vec![f.kind.clone(), embed.to_owned()];
        if let Some(enc) = &f.encoding
            && !enc.is_empty()
        {
            parts.push(enc.clone());
        }
        if let Some(sub) = &f.substitute {
            parts.push(format!("Substitute: {sub}"));
        }
        let row = adw::ActionRow::builder()
            .title(&f.name)
            .subtitle(parts.join(" • "))
            .build();
        group.add(&row);
    }

    let prefs = adw::PreferencesPage::new();
    prefs.add(&group);

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&prefs));

    let dialog = adw::Dialog::builder()
        .title("Document Fonts")
        .content_width(480)
        .content_height(420)
        .child(&toolbar)
        .build();
    dialog.present(Some(window));
}

/// A named group of settings in a popover, as GNOME's own boxed lists look.
pub fn settings_group(rows: &[gtk::Widget]) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for row in rows {
        list.append(row);
    }
    list
}

/// Asks for a picture file and gives its name and what is in it to `done`.
pub fn open_picture(
    window: &adw::ApplicationWindow,
    title: &str,
    done: impl FnOnce(&str, Vec<u8>) + 'static,
) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Pictures"));
    for mime in [
        "image/png",
        "image/jpeg",
        "image/tiff",
        "image/gif",
        "image/bmp",
        "image/jp2",
    ] {
        filter.add_mime_type(mime);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    let parent = window.clone();
    dialog.open(Some(window), None::<&gio::Cancellable>, move |result| {
        let Some(path) = result.ok().and_then(|file| file.path()) else {
            return;
        };
        let name = path.file_name().map_or_else(
            || "picture".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        match std::fs::read(&path) {
            Ok(bytes) => done(&name, bytes),
            Err(e) => {
                let body = format!("{name} could not be read: {e}");
                adw::AlertDialog::builder()
                    .heading("No Picture")
                    .body(body)
                    .close_response("ok")
                    .build()
                    .present(Some(&parent));
            }
        }
    });
}

/// The row that says which installed font stands in for letters a document's own font lacks.
fn stand_in_row(
    window: &adw::ApplicationWindow,
    view: &Rc<PageView>,
    settings: &Rc<RefCell<Settings>>,
) -> adw::ComboRow {
    let mut names: Vec<String> = window
        .pango_context()
        .list_families()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names.insert(0, "Automatic".into());
    let list: Vec<&str> = names.iter().map(String::as_str).collect();
    let row = adw::ComboRow::builder()
        .title("Stand-in font")
        .subtitle("For letters the document's font lacks")
        .model(&gtk::StringList::new(&list))
        .expression(gtk::PropertyExpression::new(
            gtk::StringObject::static_type(),
            None::<gtk::Expression>,
            "string",
        ))
        .enable_search(true)
        .build();
    let chosen = settings.borrow().fallback_font().map(str::to_owned);
    view.set_fallback_font(chosen.clone());
    if let Some(at) = chosen.and_then(|c| names.iter().position(|n| *n == c)) {
        row.set_selected(u32::try_from(at).unwrap_or(0));
    }
    let (view, settings) = (view.clone(), settings.clone());
    row.connect_selected_notify(move |row| {
        let at = row.selected() as usize;
        let family = (at > 0).then(|| names.get(at).cloned()).flatten();
        settings.borrow_mut().set_fallback_font(family.clone());
        view.set_fallback_font(family);
        if let Err(e) = settings.borrow().save() {
            eprintln!("redsnout-editor: could not save the settings: {e}");
        }
    });
    row
}

/// The "More formatting" popover: letter looks that have no button in the row, letter and word
/// spacing, outlined letters, and spelling while typing.
fn build_more_text_menu(
    window: &adw::ApplicationWindow,
    view: &Rc<PageView>,
    settings: &Rc<RefCell<Settings>>,
) -> (gtk::MenuButton, StyleSync) {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .width_request(340)
        .build();
    // Set while the controls are being filled in from the text, so that they don't format it.
    let syncing = Rc::new(Cell::new(false));

    let buttons = gtk::Box::builder()
        .spacing(6)
        .halign(gtk::Align::Center)
        .build();
    for (icon, label, action) in [
        (
            "format-text-strikethrough-symbolic",
            "Strikethrough (Ctrl+Shift+X)",
            "win.strikethrough",
        ),
        (
            "redsnout-superscript-symbolic",
            "Superscript (Ctrl+.)",
            "win.superscript",
        ),
        (
            "redsnout-subscript-symbolic",
            "Subscript (Ctrl+,)",
            "win.subscript",
        ),
    ] {
        buttons.append(&toggle_button(icon, label, action));
    }
    content.append(&buttons);

    let spin = |title: &str, range, digits, change| {
        format_spin(view, &syncing, title, range, digits, change)
    };
    let letter_spacing = spin(
        "Letter spacing",
        (-5.0, 20.0, 0.25),
        2,
        FormatChange::CharSpacing,
    );
    let word_spacing = spin(
        "Word spacing",
        (-20.0, 100.0, 0.5),
        1,
        FormatChange::WordSpacing,
    );
    let width = spin(
        "Letter width (%)",
        (50.0, 200.0, 5.0),
        0,
        FormatChange::HorizontalScale,
    );
    // Ordinary text, until the cursor is in some.
    syncing.set(true);
    letter_spacing.set_value(0.0);
    word_spacing.set_value(0.0);
    width.set_value(100.0);
    syncing.set(false);
    content.append(&settings_group(&[
        letter_spacing.clone().upcast(),
        word_spacing.clone().upcast(),
        width.clone().upcast(),
    ]));

    // Letters filled, outlined or both, and the outline.
    let modes = [
        TextRenderMode::Fill,
        TextRenderMode::Stroke,
        TextRenderMode::FillStroke,
    ];
    let look = adw::ComboRow::builder()
        .title("Letters")
        .model(&gtk::StringList::new(&[
            "Filled",
            "Outlined",
            "Filled and Outlined",
        ]))
        .build();
    let outline_color = gtk::ColorDialogButton::builder()
        .dialog(
            &gtk::ColorDialog::builder()
                .title("Outline Colour")
                .with_alpha(false)
                .build(),
        )
        .valign(gtk::Align::Center)
        .tooltip_text("Outline colour")
        .build();
    let outline_row = adw::ActionRow::builder().title("Outline colour").build();
    outline_row.add_suffix(&outline_color);
    outline_row.set_activatable_widget(Some(&outline_color));
    let outline_width = spin(
        "Outline width",
        (0.1, 20.0, 0.1),
        1,
        FormatChange::StrokeWidth,
    );
    {
        let (v, sync) = (view.clone(), syncing.clone());
        look.connect_selected_notify(move |row| {
            if let Some(mode) = modes.get(row.selected() as usize)
                && !sync.get()
            {
                v.format_keeping_focus(FormatChange::RenderMode(*mode));
            }
        });
        let (v, sync) = (view.clone(), syncing.clone());
        outline_color.connect_rgba_notify(move |button| {
            if !sync.get() {
                let c = button.rgba();
                v.format_keeping_focus(FormatChange::StrokeColor(
                    [c.red(), c.green(), c.blue()].map(f64::from),
                ));
            }
        });
    }
    content.append(&settings_group(&[
        look.clone().upcast(),
        outline_row.clone().upcast(),
        outline_width.clone().upcast(),
    ]));

    let spelling = adw::SwitchRow::builder()
        .title("Check spelling as you type")
        .active(view.spellcheck_enabled())
        .build();
    {
        let v = view.clone();
        spelling.connect_active_notify(move |row| v.set_spellcheck_enabled(row.is_active()));
    }
    let popover = gtk::Popover::new();
    content.append(&settings_group(&[spelling.upcast()]));
    content.append(&settings_group(&[
        stand_in_row(window, view, settings).upcast()
    ]));
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(640)
        .child(&content)
        .build();
    popover.set_child(Some(&scroll));

    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("More formatting")
        .popover(&popover)
        .sensitive(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("More formatting")]);

    let sync_fn: StyleSync = Rc::new(move |style| {
        for row in [&letter_spacing, &word_spacing, &width] {
            row.set_sensitive(style.is_some());
        }
        look.set_sensitive(style.is_some());
        let outlined = style.is_some_and(|s| s.render_mode != TextRenderMode::Fill);
        outline_row.set_sensitive(outlined);
        outline_width.set_sensitive(outlined);
        let Some(s) = style else { return };
        syncing.set(true);
        letter_spacing.set_value(s.char_spacing);
        word_spacing.set_value(s.word_spacing);
        width.set_value(s.scale);
        let mode = modes.iter().position(|m| *m == s.render_mode).unwrap_or(0);
        look.set_selected(u32::try_from(mode).unwrap_or(0));
        let [r, g, b] = s.stroke_color.map(|v| v as f32);
        outline_color.set_rgba(&gdk::RGBA::new(r, g, b, 1.0));
        outline_width.set_value(s.stroke_width);
        syncing.set(false);
    });

    (button, sync_fn)
}

/// Opens the interactive Spell Check dialog scanning editable blocks in the document.
fn show_spellcheck_dialog(window: &adw::ApplicationWindow, view: &Rc<PageView>) {
    let checker = SpellChecker::global();
    if !checker.is_loaded() {
        view.notify("Dictionary is still loading — try again in a moment");
        return;
    }

    struct Issue {
        page: usize,
        block: usize,
        range: std::ops::Range<usize>,
        word: String,
        before: String,
        after: String,
    }

    let collect_issues = |view: &PageView| -> Vec<Issue> {
        let mut issues = Vec::new();
        for (page, block, text) in view.spellcheck_blocks() {
            for span in checker.misspelled_spans(&text) {
                let ctx_start = text[..span.range.start]
                    .char_indices()
                    .rev()
                    .nth(24)
                    .map_or(0, |(i, _)| i);
                let ctx_end = text[span.range.end..]
                    .char_indices()
                    .nth(24)
                    .map_or(text.len(), |(i, _)| span.range.end + i);
                let before = text[ctx_start..span.range.start].replace('\n', " ");
                let after = text[span.range.end..ctx_end].replace('\n', " ");
                issues.push(Issue {
                    page,
                    block,
                    range: span.range,
                    word: span.word,
                    before,
                    after,
                });
            }
        }
        issues
    };

    let issues = Rc::new(RefCell::new(collect_issues(view)));
    let index = Rc::new(Cell::new(0usize));

    let position_lbl = gtk::Label::builder()
        .css_classes(["numeric", "dim-label"])
        .build();
    let context_lbl = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .use_markup(true)
        .selectable(false)
        .build();
    let context_card = gtk::Box::builder().css_classes(["card"]).build();
    context_lbl.set_margin_top(12);
    context_lbl.set_margin_bottom(12);
    context_lbl.set_margin_start(12);
    context_lbl.set_margin_end(12);
    context_lbl.set_hexpand(true);
    context_card.append(&context_lbl);
    let replace_entry = gtk::Entry::builder()
        .placeholder_text("Replacement word")
        .build();
    replace_entry.update_property(&[gtk::accessible::Property::Label("Replacement word")]);
    let suggestions_box = adw::WrapBox::builder()
        .child_spacing(4)
        .line_spacing(4)
        .build();

    let action_button = |icon: &str, label: &str| {
        let b = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(label)
            .css_classes(["circular"])
            .build();
        b.update_property(&[gtk::accessible::Property::Label(label)]);
        b
    };
    let ignore_btn = action_button("redsnout-spell-ignore-symbolic", "Ignore");
    let ignore_all_btn = action_button("redsnout-spell-ignore-all-symbolic", "Ignore All");
    let add_dict_btn = action_button("redsnout-dictionary-add-symbolic", "Add to Dictionary");
    let change_all_btn = action_button("redsnout-spell-change-all-symbolic", "Change All");
    let change_btn = action_button("object-select-symbolic", "Change");
    change_btn.add_css_class("suggested-action");

    let actions = gtk::Box::builder().spacing(6).build();
    actions.append(&ignore_btn);
    actions.append(&ignore_all_btn);
    actions.append(&add_dict_btn);
    let spacer = gtk::Box::builder().hexpand(true).build();
    actions.append(&spacer);
    actions.append(&change_all_btn);
    actions.append(&change_btn);

    // The finished state: one icon and one short line.
    let done_icon = gtk::Image::builder()
        .icon_name("object-select-symbolic")
        .pixel_size(32)
        .build();
    let done_lbl = gtk::Label::new(Some("No more spelling issues"));
    let done_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .build();
    done_box.append(&done_icon);
    done_box.append(&done_lbl);

    let working = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    working.append(&context_card);
    working.append(&replace_entry);
    working.append(&suggestions_box);
    working.append(&actions);

    let stack = gtk::Stack::new();
    stack.add_named(&working, Some("working"));
    stack.add_named(&done_box, Some("done"));
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();
    body.append(&stack);

    let header = adw::HeaderBar::new();
    header.pack_start(&position_lbl);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));

    let dialog = adw::Dialog::builder()
        .title("Spell Check")
        .content_width(460)
        .child(&toolbar)
        .build();

    let refresh: Rc<dyn Fn()> = {
        let issues = issues.clone();
        let index = index.clone();
        let position_lbl = position_lbl.clone();
        let context_lbl = context_lbl.clone();
        let replace_entry = replace_entry.clone();
        let suggestions_box = suggestions_box.clone();
        let stack = stack.clone();
        Rc::new(move || {
            suggestions_box.remove_all();
            let list = issues.borrow();
            let i = index.get();
            let Some(issue) = list.get(i) else {
                position_lbl.set_label("");
                replace_entry.set_text("");
                stack.set_visible_child_name("done");
                return;
            };
            stack.set_visible_child_name("working");
            position_lbl.set_label(&format!("{} / {}", i + 1, list.len()));
            // The sentence around the word, the word itself bold and in the error colour.
            let before = glib::markup_escape_text(&issue.before);
            let word = glib::markup_escape_text(&issue.word);
            let after = glib::markup_escape_text(&issue.after);
            context_lbl.set_markup(&format!(
                "…{before}<span weight=\"bold\" underline=\"error\" underline_color=\"#e01b24\" foreground=\"#e01b24\">{word}</span>{after}…"
            ));
            let sugs = checker.suggestions(&issue.word, 5);
            replace_entry.set_text(sugs.first().map(String::as_str).unwrap_or(&issue.word));
            for s in sugs {
                let chip = gtk::Button::builder()
                    .label(&s)
                    .css_classes(["flat"])
                    .build();
                let entry = replace_entry.clone();
                let sug = s;
                chip.connect_clicked(move |_| entry.set_text(&sug));
                suggestions_box.append(&chip);
            }
        })
    };

    // Ignore once
    {
        let index = index.clone();
        let refresh = refresh.clone();
        ignore_btn.connect_clicked(move |_| {
            index.set(index.get() + 1);
            refresh();
        });
    }
    // Ignore all
    {
        let issues = issues.clone();
        let index = index.clone();
        let refresh = refresh.clone();
        ignore_all_btn.connect_clicked(move |_| {
            let word = issues.borrow().get(index.get()).map(|it| it.word.clone());
            if let Some(w) = word {
                checker.ignore(&w);
                issues
                    .borrow_mut()
                    .retain(|it| !it.word.eq_ignore_ascii_case(&w));
                if index.get() > issues.borrow().len() {
                    index.set(issues.borrow().len());
                }
            }
            refresh();
        });
    }
    // Add to dictionary
    {
        let issues = issues.clone();
        let index = index.clone();
        let refresh = refresh.clone();
        add_dict_btn.connect_clicked(move |_| {
            let word = issues.borrow().get(index.get()).map(|it| it.word.clone());
            if let Some(w) = word {
                checker.add_to_dictionary(&w);
                issues
                    .borrow_mut()
                    .retain(|it| !it.word.eq_ignore_ascii_case(&w));
                if index.get() > issues.borrow().len() {
                    index.set(issues.borrow().len());
                }
            }
            refresh();
        });
    }
    // Change current
    {
        let issues = issues.clone();
        let index = index.clone();
        let view = view.clone();
        let replace_entry = replace_entry.clone();
        let refresh = refresh.clone();
        change_btn.connect_clicked(move |_| {
            let target = issues
                .borrow()
                .get(index.get())
                .map(|it| (it.page, it.block, it.range.clone()));
            let replacement = replace_entry.text().to_string();
            if let Some((page, block, range)) = target
                && !replacement.is_empty()
                && view.replace_spellcheck_word(page, block, range, &replacement)
            {
                *issues.borrow_mut() = collect_issues(&view);
                if index.get() > issues.borrow().len() {
                    index.set(issues.borrow().len());
                }
            }
            refresh();
        });
    }
    // Change all occurrences of the current word
    {
        let issues = issues.clone();
        let index = index.clone();
        let view = view.clone();
        let replace_entry = replace_entry.clone();
        let refresh = refresh.clone();
        change_all_btn.connect_clicked(move |_| {
            let word = issues.borrow().get(index.get()).map(|it| it.word.clone());
            let replacement = replace_entry.text().to_string();
            if let Some(word) = word
                && !replacement.is_empty()
            {
                view.replace_all(&word, &replacement, false, true);
                *issues.borrow_mut() = collect_issues(&view);
                if index.get() > issues.borrow().len() {
                    index.set(issues.borrow().len());
                }
            }
            refresh();
        });
    }

    refresh();
    dialog.present(Some(window));
}

/// The warning icon at the end of the text buttons: shown while the document's latest change
/// has letters that were drawn in another font. Its tooltip and its popover (for screens
/// without hovering) say which font was used.
struct FontWarning {
    button: gtk::MenuButton,
    label: gtk::Label,
}

impl FontWarning {
    fn new() -> Self {
        let label = gtk::Label::builder()
            .wrap(true)
            .max_width_chars(26)
            .xalign(0.0)
            .selectable(false)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let popover = gtk::Popover::builder().child(&label).build();
        let button = gtk::MenuButton::builder()
            .icon_name("dialog-warning-symbolic")
            .css_classes(["flat", "warning"])
            .popover(&popover)
            .visible(false)
            .build();
        Self { button, label }
    }

    /// Shows the icon with `text`, or hides it when there is nothing to warn about.
    fn set(&self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.label.set_text(text);
                self.button.set_tooltip_text(Some(text));
                self.button
                    .update_property(&[gtk::accessible::Property::Label(text)]);
                self.button.set_visible(true);
            }
            None => {
                self.button.popdown();
                self.button.set_visible(false);
            }
        }
    }
}

/// The text colour popover: the palette's colours, always in the same places, and under them
/// the colours used last (the newest first) and a button for any colour at all. Choosing a
/// colour applies it to the selected text and puts it first among the recent ones.
struct ColorPicker {
    popover: gtk::Popover,
    /// The recent colours and the custom colour button.
    recent: gtk::Grid,
    settings: Rc<RefCell<Settings>>,
    view: Rc<PageView>,
    paints: Paints,
}

/// What a colour popover's choice is for.
#[derive(Clone, Copy, PartialEq)]
enum Paints {
    Text,
    ShapeLine,
    ShapeFill,
}

impl Paints {
    /// The action a swatch of the popover sends its colour to.
    fn action(self) -> &'static str {
        match self {
            Self::Text => "win.color",
            Self::ShapeLine => "win.shape-line-color",
            Self::ShapeFill => "win.shape-fill-color",
        }
    }
}

impl ColorPicker {
    fn new(settings: Rc<RefCell<Settings>>, view: Rc<PageView>, paints: Paints) -> Rc<Self> {
        let grid = || {
            gtk::Grid::builder()
                .row_spacing(6)
                .column_spacing(6)
                .column_homogeneous(true)
                .build()
        };
        // The palette keeps its order: a colour is where it was the last time. (The colours
        // used last came first in one row with the rest, so every colour moved with use.)
        let palette = grid();
        for (i, c) in COLORS.iter().enumerate() {
            palette.attach(
                &swatch(c.2, paints.action()),
                (i % PALETTE_COLUMNS) as i32,
                (i / PALETTE_COLUMNS) as i32,
                1,
                1,
            );
        }
        let recent = grid();
        let heading = gtk::Label::builder()
            .label("Recent")
            .xalign(0.0)
            .css_classes(["caption-heading", "dim-label"])
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        if paints == Paints::ShapeFill {
            let none = gtk::Button::builder()
                .label("No fill")
                .action_name("win.shape-no-fill")
                .css_classes(["flat"])
                .build();
            let menu = gtk::Popover::static_type();
            none.connect_clicked(move |button| {
                if let Some(popover) = button.ancestor(menu).and_downcast::<gtk::Popover>() {
                    popover.popdown();
                }
            });
            content.append(&none);
        }
        content.append(&palette);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        content.append(&heading);
        content.append(&recent);
        let popover = gtk::Popover::builder().child(&content).build();
        let picker = Rc::new(Self {
            popover,
            recent,
            settings,
            view,
            paints,
        });
        // The colours used last are one list for all the popovers.
        let me = Rc::downgrade(&picker);
        picker.popover.connect_show(move |_| {
            if let Some(me) = me.upgrade() {
                me.refresh();
            }
        });
        // The recent colours are put in order once the click that closed the popover is over.
        let me = picker.clone();
        picker.popover.connect_closed(move |_| {
            let me = me.clone();
            glib::idle_add_local_once(move || me.refresh());
        });
        picker.refresh();
        picker
    }

    /// Applies a colour to the selected text and puts it first among the recent colours.
    fn pick(self: &Rc<Self>, rgb: [u8; 3]) {
        // Closed first: closing gives the keyboard focus back to the colour button, and the
        // formatting gives it to the paragraph, where typing goes on.
        self.popover.popdown();
        let colour = rgb.map(|v| f64::from(v) / 255.0);
        match self.paints {
            Paints::Text => {
                self.view.format(FormatChange::Color(colour));
            }
            Paints::ShapeLine => self.view.set_shape_style(&[ShapeChange::Line(colour)]),
            Paints::ShapeFill => self
                .view
                .set_shape_style(&[ShapeChange::Fill(Some(colour))]),
        }
        {
            let mut settings = self.settings.borrow_mut();
            settings.pin_color(rgb);
            if let Err(e) = settings.save() {
                eprintln!("redsnout-editor: could not save the settings: {e}");
            }
        }
        // Also when the popover was closed already (the colour dialog's way).
        let me = self.clone();
        glib::idle_add_local_once(move || me.refresh());
    }

    /// Fills the row of recent colours again.
    fn refresh(self: &Rc<Self>) {
        while let Some(child) = self.recent.first_child() {
            self.recent.remove(&child);
        }
        let recent = self.settings.borrow().pinned_colors();
        for (i, rgb) in recent.iter().enumerate() {
            self.recent
                .attach(&swatch(*rgb, self.paints.action()), i as i32, 0, 1, 1);
        }
        let custom = gtk::Button::builder()
            .icon_name("color-select-symbolic")
            .tooltip_text("Custom colour")
            .css_classes(["circular"])
            .halign(gtk::Align::Center)
            .build();
        custom.update_property(&[gtk::accessible::Property::Label("Custom colour")]);
        custom.set_focus_on_click(false);
        let me = self.clone();
        custom.connect_clicked(move |button| me.choose_custom(button));
        self.recent
            .attach(&custom, (PALETTE_COLUMNS - 1) as i32, 0, 1, 1);
    }

    /// Opens the system's colour dialog. The text keeps its selection meanwhile: the dialog
    /// is a window of its own, and the page and its draft are left as they are.
    fn choose_custom(self: &Rc<Self>, button: &gtk::Button) {
        let window = button.root().and_downcast::<gtk::Window>();
        let first = self.settings.borrow().pinned_colors()[0];
        let [r, g, b] = first.map(|v| f32::from(v) / 255.0);
        let initial = gdk::RGBA::new(r, g, b, 1.0);
        self.popover.popdown();
        let dialog = gtk::ColorDialog::builder()
            .title(match self.paints {
                Paints::Text => "Text colour",
                Paints::ShapeLine => "Line colour",
                Paints::ShapeFill => "Fill colour",
            })
            .modal(true)
            .with_alpha(false)
            .build();
        let me = self.clone();
        dialog.choose_rgba(
            window.as_ref(),
            Some(&initial),
            None::<&gio::Cancellable>,
            move |result| {
                // Cancelling the dialog is an error result: nothing changes then.
                if let Ok(color) = result {
                    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
                    me.pick([byte(color.red()), byte(color.green()), byte(color.blue())]);
                }
            },
        );
    }
}

/// A round swatch of a colour: it sends the colour to `action`. Its hover label
/// and screen-reader name are the palette name, or the hex code for any other colour.
fn swatch(rgb: [u8; 3], action: &str) -> gtk::Button {
    let name = match COLORS.iter().find(|c| c.2 == rgb) {
        Some(c) => c.0.to_string(),
        None => format!("#{}", hex(rgb)),
    };
    let button = gtk::Button::builder()
        .css_classes(["circular", "swatch", &swatch_class(rgb)])
        .tooltip_text(&name)
        .action_name(action)
        .action_target(&hex(rgb).to_variant())
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    button.set_focus_on_click(false);
    button
}

/// The hex code of a colour without `#`, like "1a5fb4".
fn hex([r, g, b]: [u8; 3]) -> String {
    format!("{r:02x}{g:02x}{b:02x}")
}

/// The colour of a hex code of six digits.
fn parse_hex(code: &str) -> Option<[u8; 3]> {
    if code.len() != 6 || !code.is_ascii() {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(&code[i..i + 2], 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// The CSS class that fills a swatch with the colour: the palette's own (the stylesheet has
/// those), or one made when first needed for a custom colour.
fn swatch_class(rgb: [u8; 3]) -> String {
    if let Some(c) = COLORS.iter().find(|c| c.2 == rgb) {
        return c.1.to_string();
    }
    thread_local! {
        /// The provider for custom colours and the colours it has a rule for.
        static CUSTOM: (gtk::CssProvider, RefCell<Vec<[u8; 3]>>) = {
            let provider = gtk::CssProvider::new();
            if let Some(display) = gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
            (provider, RefCell::new(Vec::new()))
        };
    }
    CUSTOM.with(|(provider, known)| {
        let mut known = known.borrow_mut();
        if !known.contains(&rgb) {
            known.push(rgb);
            let rules: String = known
                .iter()
                .map(|&[r, g, b]| {
                    let class = format!("swatch-custom-{}", hex([r, g, b]));
                    format!(".{class}, .{class}:hover {{ background: rgb({r}, {g}, {b}); }}\n")
                })
                .collect();
            provider.load_from_string(&rules);
        }
    });
    format!("swatch-custom-{}", hex(rgb))
}

/// Like [`icon_button`], but it stays pressed in while its action's state is on.
fn toggle_button(icon: &str, label: &str, action: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .action_name(action)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(reader::spoken(label))]);
    button
}

fn set_state(window: &adw::ApplicationWindow, name: &str, on: bool) {
    if let Some(action) = window
        .lookup_action(name)
        .and_downcast::<gio::SimpleAction>()
    {
        action.set_state(&on.to_variant());
    }
}

fn enable(window: &adw::ApplicationWindow, name: &str, on: bool) {
    if let Some(action) = window
        .lookup_action(name)
        .and_downcast::<gio::SimpleAction>()
    {
        action.set_enabled(on);
    }
}

impl Opener {
    /// Shows a document in the reader on top of the library, at the page it was left on and in
    /// the view the reader was last in. The reader comes at once; the file is read and opened
    /// on another thread, and the pages appear when it is (a large file takes a while).
    fn open(self: &Rc<Self>, path: &Path) {
        self.open_at(path, None);
    }

    /// Like `open`, but from the library's preview card if `from_card` is given: at its
    /// page, and instead of sliding in, the reader comes at once and the card's page flies
    /// into its place in the reader.
    fn open_at(self: &Rc<Self>, path: &Path, from_card: Option<(usize, Launch)>) {
        // Another document may be open (a file given on the command line): keep its page.
        self.leave();
        self.start_page
            .set(from_card.as_ref().map(|(page, _)| *page));
        self.doc_title.replace(None);
        self.set_titles(path);
        self.view.show_loading();
        self.ui.document_closed();
        match from_card {
            Some((page, launch)) => {
                self.nav.set_animate_transitions(false);
                self.push_reader();
                self.nav.set_animate_transitions(true);
                self.fly(page, launch);
            }
            None => self.push_reader(),
        }
        let password = props::password_for(&self.passwords, path);
        self.load(path.to_path_buf(), None, password);
    }

    /// Reads the file at `path` (unless its `bytes` are already read) and opens it with
    /// `password` on another thread, then shows it. A document that asks for a password asks
    /// in a dialog, and is opened again with the one typed (the file is not read again).
    fn load(self: &Rc<Self>, path: PathBuf, bytes: Option<Arc<Vec<u8>>>, password: Option<String>) {
        let ticket = self.loading.get();
        let file = path.clone();
        let tried = password.clone();
        let handle = std::thread::spawn(move || {
            let bytes = match bytes {
                Some(bytes) => bytes,
                None => match std::fs::read(&file) {
                    Ok(bytes) => Arc::new(bytes),
                    Err(e) => return Err(format!("{}: {e}", file.display())),
                },
            };
            let opened =
                pages::open_session(&file.to_string_lossy(), bytes.clone(), tried.as_deref());
            Ok((bytes, opened))
        });
        let me = self.clone();
        let mut handle = Some(handle);
        glib::timeout_add_local(Duration::from_millis(5), move || {
            if !handle.as_ref().is_some_and(|h| h.is_finished()) {
                return glib::ControlFlow::Continue;
            }
            let Some(Ok(loaded)) = handle.take().map(|h| h.join()) else {
                me.flight.end();
                me.view.show_error(&format!(
                    "{}: opening it failed unexpectedly",
                    path.display()
                ));
                return glib::ControlFlow::Break;
            };
            if me.loading.get() != ticket {
                // Left (or another document opened) meanwhile.
                std::thread::spawn(move || drop(loaded));
                return glib::ControlFlow::Break;
            }
            match loaded {
                Err(message) => {
                    me.flight.end();
                    me.view.show_error(&message);
                }
                Ok((_, Ok((session, id)))) => {
                    if let Some(password) = &password {
                        props::remember_password(&me.passwords, &path, password);
                    }
                    me.show(&path, session, id);
                }
                Ok((bytes, Err(e @ (OpenError::NeedsPassword | OpenError::WrongPassword)))) => {
                    me.flight.end();
                    let name = path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    let wrong = matches!(e, OpenError::WrongPassword) && password.is_some();
                    let (again, file) = (me.clone(), path.clone());
                    lock::ask_password(&me.window, &name, wrong, move |typed| {
                        if again.loading.get() == ticket {
                            again.load(file, Some(bytes), Some(typed));
                        }
                    });
                }
                Ok((_, Err(e))) => {
                    me.flight.end();
                    let name = path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    me.view.show_error(&format!("{name}: {e}"));
                }
            }
            glib::ControlFlow::Break
        });
    }

    /// Flies the card's page from the card to page `page` of the reader: at once towards a
    /// guess of its place, then, once the document is open and the page laid out, to it.
    fn fly(&self, page: usize, launch: Launch) {
        let layer = self.flight.widget().clone();
        let to_layer = |r: gtk::graphene::Rect| {
            Rect::new(
                f64::from(r.x()),
                f64::from(r.y()),
                f64::from(r.width()),
                f64::from(r.height()),
            )
        };
        let Some(origin) = self
            .window
            .compute_point(&layer, &gtk::graphene::Point::new(0.0, 0.0))
        else {
            return;
        };
        let from = Rect::new(
            launch.from.x + f64::from(origin.x()),
            launch.from.y + f64::from(origin.y()),
            launch.from.w,
            launch.from.h,
        );
        let aspect = launch.from.w / launch.from.h.max(1.0);
        self.flight.start(&launch.paintable, from);
        let (flight, view) = (self.flight.clone(), self.view.clone());
        // Right after the reader comes, its size is still the one it had last time or is
        // changing: a guess counts only when two frames in a row give the same one, inside
        // the window.
        let last_guess: Cell<Option<Rect>> = Cell::new(None);
        self.window.add_tick_callback(move |_, _| {
            if !flight.is_flying() {
                return glib::ControlFlow::Break;
            }
            let guess = view.estimated_place(aspect, &layer).map(to_layer);
            if let Some(guess) = guess
                && last_guess.get() == Some(guess)
                && guess.x >= 0.0
                && guess.y >= 0.0
                && guess.x + guess.w <= f64::from(layer.width()) + 0.5
                && guess.y < f64::from(layer.height())
            {
                flight.estimate(guess);
            }
            last_guess.set(guess);
            let count = view.page_count();
            if count > 0
                && let Some((place, drawn)) = view.page_place(page.min(count - 1), &layer)
            {
                flight.land(to_layer(place), drawn);
            }
            glib::ControlFlow::Continue
        });
    }

    fn set_titles(&self, path: &Path) {
        let title = self
            .doc_title
            .borrow()
            .clone()
            .unwrap_or_else(|| library::display_name(path));
        self.title_base.replace(title);
        self.update_title(false);
    }

    fn update_title(&self, dirty: bool) {
        let base = self.title_base.borrow();
        let shown = if dirty {
            format!("• {base}")
        } else {
            base.clone()
        };
        self.window.set_title(Some(&shown));
        self.reader.set_title(&shown);
    }

    /// Opens a newly created blank document (`spec`) in the reader with the cursor blinking
    /// inside its top-left margins, ready to type like MS Word.
    fn open_new(
        &self,
        spec: &NewDocSpec,
        session: pdfcraft_engine::Session,
        id: pdfcraft_engine::DocId,
    ) {
        self.leave();
        self.doc_title.replace(None);
        self.title_base.replace("Untitled".to_owned());
        self.update_title(false);
        self.ui.document_closed();
        self.push_reader();
        let view_mode = self.settings.borrow().view().to_string();
        self.view.set_view_mode(reader::mode_from_name(&view_mode));
        self.view.zoom_natural();
        self.view.adopt_new(spec, session, id);
        // To the user it is not changed yet, though it is on no disk.
        self.update_title(self.view.is_dirty());
        self.ui.document_opened();
        self.current.replace(None);
    }

    /// Updates `current` and titles after saving an untitled document or Save As to `path`.
    fn set_saved_path(&self, path: &Path) {
        let changed = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        self.current.replace(Some((path.to_path_buf(), changed)));
        self.set_titles(path);
    }

    fn push_reader(&self) {
        if self.nav.visible_page().as_ref() != Some(&self.reader) {
            self.nav.push(&self.reader);
        }
    }

    /// Shows document `id` of `session`, opened from `path`, at the page it was left on and in
    /// the view the reader was last in.
    fn show(&self, path: &Path, session: pdfcraft_engine::Session, id: pdfcraft_engine::DocId) {
        let view = self.settings.borrow().view().to_string();
        self.view.set_view_mode(reader::mode_from_name(&view));
        // Every document opens fitted to the window (and follows it when resized).
        self.view.zoom_fit();
        // The header shows the document as the library calls it: the title in the PDF.
        let title = session.get(id).and_then(|d| props::clean(&d.info.title));
        self.doc_title.replace(title);
        self.set_titles(path);
        self.view.adopt(&path.to_string_lossy(), session, id);
        self.ui.document_opened();
        let pages = self.view.page_count();
        if pages > 0 {
            let page = {
                let mut settings = self.settings.borrow_mut();
                let page = match self.start_page.take() {
                    Some(page) => page.min(pages - 1),
                    None => settings.last_page(path, pages),
                };
                settings.record_open(path, pages);
                page
            };
            self.save_settings();
            self.view.go_to_page(page);
            let changed = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            self.current.replace(Some((path.to_path_buf(), changed)));
        }
    }

    /// The document being read is left: its page and the reader's view are stored. Gives
    /// the document's path if its file changed since it was opened (it was saved).
    fn leave(&self) -> Option<PathBuf> {
        // A document still being opened is not shown when it is ready.
        self.loading.set(self.loading.get() + 1);
        self.flight.end();
        let (path, opened_at) = self.current.take()?;
        self.ui.document_closed();
        {
            let mut settings = self.settings.borrow_mut();
            // What the file has on disk (unsaved page changes are not in it).
            let saved = self.view.saved_page_count();
            let page = self.view.current_page();
            settings.set_page(&path, if saved > 0 { page.min(saved - 1) } else { page });
            if saved > 0 {
                settings.set_pages(&path, saved);
            }
            settings.set_view(reader::mode_name(self.view.view_mode()));
        }
        self.save_settings();
        let now = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        (now != opened_at).then_some(path)
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.borrow().save() {
            eprintln!("redsnout-editor: could not save the settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_font_size_is_brought_within_the_sizes_text_can_have() {
        assert_eq!(typed_size(" 11,5 "), Some(11.5));
        assert_eq!(typed_size("999"), Some(500.0));
        assert_eq!(typed_size("0"), Some(1.0));
        assert_eq!(typed_size("-5"), Some(1.0));
        assert_eq!(typed_size("abc"), None);
        assert_eq!(typed_size("inf"), None);
        assert_eq!(typed_size(""), None);
    }
}
