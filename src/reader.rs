//! The reader's controls, all stock libadwaita: the header bar (back, side panel; the page
//! selector, the view button, search and save), the zoom button that the window puts in the
//! formatting row, the search bar that slides down under that row, and the side panel beside
//! the pages (see `sidebar.rs`).
//!
//! The controls keep no state of their own. They ask the page view to do things, and the
//! page view's view-change callback tells them what to show.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::organize::Organize;
use crate::pages::{PageView, ViewMode};
use crate::sidebar::Sidebar;

/// How wide the side panel is.
const PANEL_WIDTH: f64 = 300.0;
/// How long typing must pause before the search starts.
const SEARCH_PAUSE: Duration = Duration::from_millis(250);

/// The name a view has in the settings file.
pub fn mode_name(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Scroll => "scroll",
        ViewMode::Single => "single",
        ViewMode::Double => "double",
    }
}

/// The view a settings-file name stands for; an unknown name gives the scrolling view.
pub fn mode_from_name(name: &str) -> ViewMode {
    match name {
        "single" => ViewMode::Single,
        "double" => ViewMode::Double,
        _ => ViewMode::Scroll,
    }
}

/// The icon that stands for a view.
fn mode_icon(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Scroll => "view-continuous-symbolic",
        ViewMode::Single => "view-paged-symbolic",
        ViewMode::Double => "view-dual-symbolic",
    }
}

/// Whether there is a page before and one after the current one (`current` counted from 0;
/// in the double view it is the left page of the spread).
fn can_turn(current: usize, count: usize, mode: ViewMode) -> (bool, bool) {
    let shown = if mode == ViewMode::Double { 2 } else { 1 };
    (current > 0, current + shown < count)
}

/// The page number typed into the page entry, counted from 0: pages are counted from 1 for
/// the reader, and a number outside the document is moved to its first or last page.
/// Anything that is not a number gives `None`.
fn typed_page(text: &str, count: usize) -> Option<usize> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Too many digits for a number is still a number: far past the end.
    let number = text.parse::<usize>().unwrap_or(usize::MAX);
    Some(number.clamp(1, count.max(1)) - 1)
}

/// What stands after the page entry: the number of pages, and with the document's own page
/// numbers also which page by place this is, as GNOME's document viewer says it.
fn total_text(current: usize, count: usize, labelled: bool) -> String {
    if labelled {
        format!("({} of {count})", current + 1)
    } else {
        format!("/ {count}")
    }
}

/// The page (from 0) with the label typed: written as it is, or else in other letters' case.
fn typed_label(text: &str, labels: &[String]) -> Option<usize> {
    let text = text.trim();
    labels
        .iter()
        .position(|l| l == text)
        .or_else(|| labels.iter().position(|l| l.eq_ignore_ascii_case(text)))
}

/// A button's name as a screen reader says it: its hover label without the keys in brackets
/// at its end ("Bold (Ctrl+B)" is "Bold").
pub fn spoken(label: &str) -> &str {
    match label.rsplit_once(" (") {
        Some((name, keys))
            if keys.ends_with(')')
                && ["Ctrl+", "Alt+", "Shift+", "F"]
                    .iter()
                    .any(|k| keys.starts_with(k)) =>
        {
            name
        }
        _ => label,
    }
}

/// A flat button showing only a symbolic icon, with a hover label and a screen-reader name.
pub fn icon_button(icon: &str, label: &str, action: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(spoken(label))]);
    button.set_action_name(Some(action));
    button
}

/// Undo and Redo, which lead both the formatting row and the row of page tools. The text
/// being typed into keeps the keyboard when they are clicked.
pub fn undo_buttons() -> [gtk::Button; 2] {
    [
        icon_button("edit-undo-symbolic", "Undo (Ctrl+Z)", "win.undo"),
        icon_button("edit-redo-symbolic", "Redo (Ctrl+Shift+Z)", "win.redo"),
    ]
    .map(|button| {
        button.set_focus_on_click(false);
        button
    })
}

/// A toggle button with only an icon, a hover label and a screen-reader name.
fn icon_toggle(icon: &str, label: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(spoken(label))]);
    button
}

/// A button with only an icon that never takes the keyboard from the text being typed into.
fn page_button(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .focus_on_click(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

/// The widgets whose look follows the page view.
struct Bar {
    page_box: gtk::Box,
    previous: gtk::Button,
    next: gtk::Button,
    entry: gtk::Entry,
    total: gtk::Label,
    view_button: gtk::MenuButton,
    views: adw::ToggleGroup,
    zoom_button: gtk::MenuButton,
    zoom_label: gtk::Label,
    /// The zoom chosen in the zoom button's menu: "fit", or a number of percent.
    zoom: gio::SimpleAction,
    /// True while the Organize Pages view is open, which has no use for the page controls.
    organizing: Cell<bool>,
    /// True while the page entry has the keyboard, so the page shown there is left alone.
    typing: Cell<bool>,
    /// True while the controls are set from the page view, so that does not count as a click.
    syncing: Cell<bool>,
}

impl Bar {
    fn refresh(&self, view: &PageView) {
        let count = view.page_count();
        let current = view.current_page();
        let mode = view.view_mode();
        self.page_box
            .set_visible(count > 0 && !self.organizing.get());
        self.zoom_button.set_sensitive(count > 0);
        let percent = format!("{:.0}", view.zoom_level() * 100.0);
        self.zoom_label.set_label(&format!("{percent}%"));
        let chosen = if view.is_zoom_fit() { "fit" } else { &percent };
        self.zoom.set_state(&chosen.to_variant());
        let (back, on) = can_turn(current, count, mode);
        self.previous.set_sensitive(back);
        self.next.set_sensitive(on);
        let label = view
            .page_labels()
            .and_then(|labels| labels.into_iter().nth(current));
        self.total
            .set_label(&total_text(current, count, label.is_some()));
        // A document's own page numbers can be letters, and longer than plain numbers.
        let labelled = label.is_some();
        self.entry.set_input_purpose(if labelled {
            gtk::InputPurpose::FreeForm
        } else {
            gtk::InputPurpose::Digits
        });
        self.entry.set_max_length(if labelled { 0 } else { 9 });
        let letters = label.as_ref().map_or(0, |l| l.chars().count());
        let width = letters.clamp(4, 12) as i32;
        self.entry.set_width_chars(width);
        self.entry.set_max_width_chars(width);
        if !self.typing.get() {
            self.entry
                .set_text(&label.unwrap_or_else(|| (current + 1).to_string()));
        }
        self.syncing.set(true);
        self.views.set_active_name(Some(mode_name(mode)));
        self.view_button.set_icon_name(mode_icon(mode));
        self.syncing.set(false);
    }
}

/// The reader's screen: the header bar, the search bar, and the pages with the side panel
/// beside them.
pub struct Reader {
    header: adw::HeaderBar,
    /// Where the page controls and the view button go in a compact window.
    bottom: gtk::ActionBar,
    /// The header bar's controls that move to the bottom bar, and whether they are there.
    movable: Movable,
    compact: Cell<bool>,
    phone: Cell<bool>,
    search_bar: gtk::SearchBar,
    split: adw::OverlaySplitView,
    /// The pages to read (with the side panel), or the Organize Pages view.
    stack: gtk::Stack,
    organize: Rc<Organize>,
    panel: gtk::ToggleButton,
    /// Whether the user wants the side panel shown (see `build`).
    panel_wanted: Rc<Cell<bool>>,
    back: gtk::Button,
    search_toggle: gtk::ToggleButton,
    replace_toggle: gtk::ToggleButton,
    sidebar: Rc<Sidebar>,
    search: Rc<Search>,
    bar: Rc<Bar>,
    view: Rc<PageView>,
    /// What the View button's popover shows.
    view_box: gtk::Box,
}

/// The controls that leave the header bar for the bottom bar when the window is compact.
struct Movable {
    page_box: gtk::Box,
    view_button: gtk::MenuButton,
    /// Save As and Save: in `save_slot` in the header bar, or at the start of the bottom bar
    /// in a window as narrow as a phone.
    save_box: gtk::Box,
    save_slot: gtk::Box,
}

impl Reader {
    /// The bottom bar, empty (and not shown) unless the window is compact.
    pub fn bottom_bar(&self) -> &gtk::ActionBar {
        &self.bottom
    }

    /// A compact (phone-sized) window: the page controls and the view button move from the
    /// header bar into the bottom bar; the header keeps back, the side panel, search and save.
    /// Not compact: they go back.
    pub fn set_compact(&self, compact: bool) {
        if self.compact.replace(compact) == compact {
            return;
        }
        let m = &self.movable;
        let (header, bottom) = (&self.header, &self.bottom);
        if compact {
            header.remove(&m.page_box);
            header.remove(&m.view_button);
            bottom.set_center_widget(Some(&m.page_box));
            bottom.pack_end(&m.view_button);
        } else {
            bottom.set_center_widget(gtk::Widget::NONE);
            bottom.remove(&m.view_button);
            header.pack_end(&m.view_button);
            header.pack_end(&m.page_box);
        }
    }

    /// A window as narrow as a phone: Save As and Save move from the header bar to the start
    /// of the bottom bar (which shows then), for the header bar had no room for its own close
    /// button at 360 or 400 pixels. Not that narrow: they go back.
    pub fn set_phone(&self, phone: bool) {
        if self.phone.replace(phone) == phone {
            return;
        }
        let (save_box, slot) = (&self.movable.save_box, &self.movable.save_slot);
        if phone {
            slot.remove(save_box);
            self.bottom.pack_start(save_box);
        } else {
            self.bottom.remove(save_box);
            slot.append(save_box);
        }
    }

    /// The header bar: back, side panel; page selector, view, search, save.
    pub fn header(&self) -> &adw::HeaderBar {
        &self.header
    }

    /// The button with the zoom and the menu to change it, to go in the formatting row.
    pub fn zoom_button(&self) -> &gtk::MenuButton {
        &self.bar.zoom_button
    }

    /// Adds something below the ways to view the pages, in the View button's popover.
    pub fn add_view_setting(&self, widget: &impl IsA<gtk::Widget>) {
        self.view_box.append(widget);
    }

    /// The keyboard moved to `focus` (see `Search::note_focus`).
    pub fn note_focus(&self, focus: Option<&gtk::Widget>) {
        self.search.note_focus(focus, self.view.widget());
    }

    /// Ctrl+A goes to the search bar, open and used last (see `Search::take_select_all`).
    pub fn search_takes_select_all(&self) -> bool {
        self.search.take_select_all()
    }

    /// The search bar, to go under the formatting row.
    pub fn search_bar(&self) -> &gtk::SearchBar {
        &self.search_bar
    }

    /// What fills the window below the bars: the pages to read, or to organize.
    pub fn content(&self) -> &gtk::Stack {
        &self.stack
    }

    /// The row of page tools of the Organize Pages view, to go where the formatting row is.
    pub fn organize_bar(&self) -> &adw::WrapBox {
        self.organize.bar()
    }

    /// Whether the Organize Pages view is open.
    pub fn organizing(&self) -> bool {
        self.bar.organizing.get()
    }

    /// Opens or closes the Organize Pages view.
    pub fn set_organizing(&self, on: bool) {
        if self.organizing() == on || (on && self.view.page_count() == 0) {
            return;
        }
        if on {
            self.view.stop_editing();
            self.search.close();
        }
        self.bar.organizing.set(on);
        for widget in [
            self.panel.upcast_ref::<gtk::Widget>(),
            self.search_toggle.upcast_ref(),
            self.replace_toggle.upcast_ref(),
            self.movable.view_button.upcast_ref(),
        ] {
            widget.set_visible(!on);
        }
        let label = if on { "Back to reading" } else { "Library" };
        self.back.set_tooltip_text(Some(label));
        self.back
            .update_property(&[gtk::accessible::Property::Label(label)]);
        self.organize.bar().set_visible(on);
        self.stack
            .set_visible_child_name(if on { "organize" } else { "read" });
        if on {
            self.organize.start();
        }
        self.bar.refresh(&self.view);
    }

    /// The side panel and the pages.
    pub fn widget(&self) -> &adw::OverlaySplitView {
        &self.split
    }

    /// Ctrl+F: shows the search bar with the keyboard in it and its text selected.
    pub fn open_search(&self) {
        self.search.open(false);
    }

    /// Ctrl+H: shows the search bar in its Replace mode.
    pub fn open_replace(&self) {
        self.search.open(true);
    }

    /// F9: shows or hides the side panel.
    pub fn toggle_panel(&self) {
        let on = !self.panel.is_active();
        self.panel_wanted.set(on);
        self.panel.set_active(on);
    }

    pub fn zoom_in(&self) {
        if self.organizing() {
            self.organize.zoom(true);
            return;
        }
        self.view.zoom_in();
        self.bar.refresh(&self.view);
    }

    pub fn zoom_out(&self) {
        if self.organizing() {
            self.organize.zoom(false);
            return;
        }
        self.view.zoom_out();
        self.bar.refresh(&self.view);
    }

    pub fn zoom_fit(&self) {
        self.view.zoom_fit();
        self.bar.refresh(&self.view);
    }

    /// A document was opened: the search bar and the side panel start over.
    pub fn document_opened(&self) {
        self.search.close();
        self.sidebar.document_opened(&self.view);
        self.organize.load(self.view.page_count());
        // The keys go to the pages at once: Page Down, Ctrl+End and Ctrl+Home did nothing
        // before a click, the focus being on a header button.
        self.view.focus_pages();
    }

    /// The document was left: no search or Organize Pages view is left behind.
    pub fn document_closed(&self) {
        self.search.close();
        if self.organizing() {
            // Through the action, whose state the button shows.
            let _ = self.stack.activate_action("win.organize", None);
        }
    }
}

/// The search bar's contents (Find + toggleable Replace row).
struct Search {
    view: std::rc::Weak<PageView>,
    bar: gtk::SearchBar,
    entry: gtk::SearchEntry,
    match_case: gtk::ToggleButton,
    whole_words: gtk::ToggleButton,
    /// The header bar's two buttons; at most one is on, and it says which mode the bar is in.
    search_toggle: gtk::ToggleButton,
    replace_toggle: gtk::ToggleButton,
    /// True while the code sets the two header buttons, so their handlers stay quiet.
    syncing: Cell<bool>,
    /// Whether the bar is in the Replace mode (when it is shown).
    replace_mode: Cell<bool>,
    /// The widgets only the Search mode shows, and only the Replace mode shows.
    search_only: Vec<gtk::Widget>,
    replace_only: Vec<gtk::Widget>,
    replace_entry: gtk::Entry,
    replace_btn: gtk::Button,
    replace_all_btn: gtk::Button,
    counter: gtk::Label,
    previous: gtk::Button,
    next: gtk::Button,
    /// The query & options last searched for, so Enter on unchanged text means "next match".
    searched: RefCell<(String, bool, bool)>,
    /// The bar was used last: the keyboard was in it after it was last on the pages.
    in_use: Cell<bool>,
    /// The bar's entry the keyboard was in last.
    last_entry: RefCell<Option<gtk::Widget>>,
}

/// The match counter's text: the current match's place among the matches found so far, with
/// dots after it while pages are still being searched.
fn counter_text(count: usize, current: Option<usize>, searching: bool) -> String {
    let text = match (count, current) {
        (0, _) => "0 / 0".to_owned(),
        (n, Some(c)) => format!("{} / {n}", c + 1),
        (n, None) => format!("0 / {n}"),
    };
    if searching { text + "…" } else { text }
}

impl Search {
    /// Shows the bar in the Search mode (`Some(false)`), in the Replace mode (`Some(true)`), or
    /// hides it (`None`), and sets the two header buttons to match.
    fn set_mode(&self, mode: Option<bool>) {
        self.syncing.set(true);
        if let Some(replace) = mode {
            self.replace_mode.set(replace);
        }
        self.search_toggle.set_active(mode == Some(false));
        self.replace_toggle.set_active(mode == Some(true));
        self.syncing.set(false);
        if let Some(replace) = mode {
            for widget in &self.search_only {
                widget.set_visible(!replace);
            }
            for widget in &self.replace_only {
                widget.set_visible(replace);
            }
        }
        self.bar.set_search_mode(mode.is_some());
    }

    /// Opens the bar in a mode (or switches it to that mode) with the keyboard in it.
    fn open(&self, with_replace: bool) {
        let already = self.bar.is_search_mode() && self.replace_mode.get() == with_replace;
        if !already {
            self.set_mode(Some(with_replace));
        }
        self.focus(with_replace);
    }

    /// Puts the keyboard in the Find entry; in the Replace mode with something to find, in the
    /// Replace entry.
    fn focus(&self, with_replace: bool) {
        if with_replace && !self.entry.text().trim().is_empty() {
            self.replace_entry.grab_focus();
            self.replace_entry.select_region(0, -1);
        } else {
            self.entry.grab_focus();
            self.entry.select_region(0, -1);
        }
    }

    /// The keyboard moved to `focus`: into the bar, or onto the pages (or elsewhere, which
    /// changes nothing).
    fn note_focus(&self, focus: Option<&gtk::Widget>, pages: &gtk::Widget) {
        let Some(focus) = focus else { return };
        if focus.is_ancestor(&self.bar) {
            self.in_use.set(true);
            for entry in [
                self.entry.upcast_ref::<gtk::Widget>(),
                self.replace_entry.upcast_ref(),
            ] {
                if focus == entry || focus.is_ancestor(entry) {
                    self.last_entry.replace(Some(entry.clone()));
                }
            }
        } else if focus == pages || focus.is_ancestor(pages) {
            self.in_use.set(false);
        }
    }

    /// Ctrl+A while the bar is open and was used last: the keyboard goes back to the entry it
    /// was in, with all its text selected, as Ctrl+A in that entry does. It is not taken for the
    /// document's text: a tester's Ctrl+A and new query, meant for the Find entry after a click
    /// on Replace, emptied the text of every page of a 213-page book. Gives whether it did.
    fn take_select_all(&self) -> bool {
        if !self.bar.is_search_mode() || !self.in_use.get() {
            return false;
        }
        let entry = self
            .last_entry
            .borrow()
            .clone()
            .filter(|e| e.is_visible())
            .unwrap_or_else(|| self.entry.clone().upcast());
        entry.grab_focus();
        if let Some(editable) = entry.dynamic_cast_ref::<gtk::Editable>() {
            editable.select_region(0, -1);
        }
        true
    }

    /// Hides the bar and ends the search, with its marks on the pages.
    fn close(&self) {
        self.set_mode(None);
        self.reset();
    }

    /// Ends the search, with its marks on the pages.
    fn reset(&self) {
        self.searched.replace((String::new(), false, false));
        self.entry.set_text("");
        // The text to replace with goes with the search: left in its entry, the next document
        // opened showed it again, ready for a Replace All nobody typed.
        self.replace_entry.set_text("");
        if let Some(view) = self.view.upgrade() {
            view.clear_search();
        }
        self.refresh();
    }

    /// Searches for the text in the entry, unless that is what was searched for last.
    /// Gives whether it was new.
    fn run(&self) -> bool {
        let text = self.entry.text().trim().to_owned();
        let case_sensitive = self.match_case.is_active();
        let whole_words = self.whole_words.is_active();
        let key = (text.clone(), case_sensitive, whole_words);
        if *self.searched.borrow() == key {
            return false;
        }
        self.searched.replace(key);
        if let Some(view) = self.view.upgrade() {
            view.search_opts(&text, case_sensitive, whole_words);
        }
        true
    }

    fn replace_current(&self) {
        self.run();
        let find = self.entry.text();
        let with = self.replace_entry.text();
        if let Some(view) = self.view.upgrade() {
            view.replace_current(
                &find,
                &with,
                self.match_case.is_active(),
                self.whole_words.is_active(),
            );
        }
    }

    fn replace_all(&self) {
        self.run();
        let find = self.entry.text();
        let with = self.replace_entry.text();
        if let Some(view) = self.view.upgrade() {
            view.replace_all(
                &find,
                &with,
                self.match_case.is_active(),
                self.whole_words.is_active(),
            );
        }
    }

    fn refresh(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let count = view.search_count();
        self.counter.set_label(&counter_text(
            count,
            view.search_current(),
            view.is_searching(),
        ));
        let has_query = !self.entry.text().trim().is_empty();
        self.previous.set_sensitive(count > 0);
        self.next.set_sensitive(count > 0);
        self.replace_btn.set_sensitive(count > 0);
        self.replace_all_btn.set_sensitive(has_query);
    }
}

/// Builds the search & replace bar. Typing into the reader never starts a search: the keys belong
/// to the paragraph being edited.
/// The least width of the search bar's fields, in letters.
const SEARCH_FIELD_CHARS: i32 = 4;

fn search_bar(
    view: &Rc<PageView>,
    search_toggle: &gtk::ToggleButton,
    replace_toggle: &gtk::ToggleButton,
) -> Rc<Search> {
    // The two fields may get narrow (they grow with the room there is): at their own least
    // width the bar did not fit a window 360 or 400 pixels wide, and its last buttons and
    // its close button were cut off.
    let entry = gtk::SearchEntry::builder()
        .search_delay(SEARCH_PAUSE.as_millis() as u32)
        .hexpand(true)
        .width_chars(SEARCH_FIELD_CHARS)
        .placeholder_text("Find")
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Search in document")]);

    let match_case = gtk::ToggleButton::builder()
        .icon_name("redsnout-match-case-symbolic")
        .css_classes(["flat"])
        .tooltip_text("Match case")
        .build();
    match_case.update_property(&[gtk::accessible::Property::Label("Match case")]);

    let whole_words = gtk::ToggleButton::builder()
        .icon_name("redsnout-whole-word-symbolic")
        .css_classes(["flat"])
        .tooltip_text("Whole words")
        .build();
    whole_words.update_property(&[gtk::accessible::Property::Label("Whole words")]);

    let counter = gtk::Label::builder()
        .label(counter_text(0, None, false))
        .css_classes(["numeric", "dim-label"])
        .build();
    let previous = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text("Previous match")
        .build();
    previous.update_property(&[gtk::accessible::Property::Label("Previous match")]);
    let next = gtk::Button::builder()
        .icon_name("go-down-symbolic")
        .tooltip_text("Next match")
        .build();
    next.update_property(&[gtk::accessible::Property::Label("Next match")]);

    let find_row = gtk::Box::builder().spacing(6).build();
    let replace_entry = gtk::Entry::builder()
        .hexpand(true)
        .width_chars(SEARCH_FIELD_CHARS)
        .placeholder_text("Replace")
        .build();
    replace_entry.update_property(&[gtk::accessible::Property::Label("Replace with")]);
    let replace_btn = gtk::Button::builder()
        .icon_name("redsnout-replace-symbolic")
        .tooltip_text("Replace")
        .sensitive(false)
        .build();
    replace_btn.update_property(&[gtk::accessible::Property::Label("Replace")]);
    let replace_all_btn = gtk::Button::builder()
        .icon_name("redsnout-replace-all-symbolic")
        .tooltip_text("Replace All")
        .sensitive(false)
        .build();
    replace_all_btn.update_property(&[gtk::accessible::Property::Label("Replace All")]);
    for widget in [
        entry.upcast_ref::<gtk::Widget>(),
        match_case.upcast_ref(),
        whole_words.upcast_ref(),
        counter.upcast_ref(),
        previous.upcast_ref(),
        next.upcast_ref(),
        replace_entry.upcast_ref(),
        replace_btn.upcast_ref(),
        replace_all_btn.upcast_ref(),
    ] {
        find_row.append(widget);
    }
    // One row: the Find entry and its two options always (they count for Replace too: hidden
    // there, a Match case left on changed what Replace All replaced, unseen), then what the
    // Search mode or the Replace mode needs.
    let search_only: Vec<gtk::Widget> = vec![
        counter.clone().upcast(),
        previous.clone().upcast(),
        next.clone().upcast(),
    ];
    let replace_only: Vec<gtk::Widget> = vec![
        replace_entry.clone().upcast(),
        replace_btn.clone().upcast(),
        replace_all_btn.clone().upcast(),
    ];
    for widget in &replace_only {
        widget.set_visible(false);
    }

    let column = find_row;

    let clamp = adw::Clamp::builder()
        .maximum_size(600)
        .child(&column)
        .build();
    let bar = gtk::SearchBar::builder().child(&clamp).build();
    bar.connect_entry(&entry);

    let search = Rc::new(Search {
        view: Rc::downgrade(view),
        bar: bar.clone(),
        entry: entry.clone(),
        match_case: match_case.clone(),
        whole_words: whole_words.clone(),
        search_toggle: search_toggle.clone(),
        replace_toggle: replace_toggle.clone(),
        syncing: Cell::new(false),
        replace_mode: Cell::new(false),
        search_only,
        replace_only,
        replace_entry: replace_entry.clone(),
        replace_btn: replace_btn.clone(),
        replace_all_btn: replace_all_btn.clone(),
        counter,
        previous: previous.clone(),
        next: next.clone(),
        searched: RefCell::new((String::new(), false, false)),
        in_use: Cell::new(false),
        last_entry: RefCell::new(None),
    });
    // A click on one of the bar's buttons leaves the keyboard in the entry it was in: on the
    // button, Ctrl+A and the letters typed next went to the pages (see `take_select_all`).
    for button in [
        match_case.upcast_ref::<gtk::Widget>(),
        whole_words.upcast_ref(),
        previous.upcast_ref(),
        next.upcast_ref(),
        replace_btn.upcast_ref(),
        replace_all_btn.upcast_ref(),
    ] {
        button.set_focus_on_click(false);
    }
    search.refresh();

    // Hiding the bar by any means (Escape, the header button) ends the search.
    let me = Rc::downgrade(&search);
    bar.connect_search_mode_enabled_notify(move |bar| {
        if let Some(search) = me.upgrade() {
            if bar.is_search_mode() {
                search.entry.grab_focus();
                search.entry.select_region(0, -1);
            } else {
                search.set_mode(None);
                search.reset();
            }
        }
    });
    // The header buttons: turning one on switches the bar to its mode, turning the active one
    // off closes the bar.
    for (toggle, replace) in [(search_toggle, false), (replace_toggle, true)] {
        let me = Rc::downgrade(&search);
        toggle.connect_toggled(move |toggle| {
            let Some(search) = me.upgrade() else {
                return;
            };
            if search.syncing.get() {
                return;
            }
            if toggle.is_active() {
                search.open(replace);
            } else {
                search.close();
            }
        });
    }
    let me = Rc::downgrade(&search);
    view.connect_search_change(move || {
        if let Some(search) = me.upgrade() {
            search.refresh();
        }
    });
    // Typing searches after a short pause; Enter searches at once, or goes to the next match.
    let me = Rc::downgrade(&search);
    entry.connect_search_changed(move |_| {
        if let Some(search) = me.upgrade() {
            search.run();
            search.refresh();
        }
    });
    for toggle in [&match_case, &whole_words] {
        let me = Rc::downgrade(&search);
        toggle.connect_toggled(move |_| {
            if let Some(search) = me.upgrade() {
                search.run();
            }
        });
    }
    let me = Rc::downgrade(&search);
    entry.connect_activate(move |_| {
        if let Some(search) = me.upgrade()
            && !search.run()
            && let Some(view) = search.view.upgrade()
        {
            view.search_next();
        }
    });
    let me = Rc::downgrade(&search);
    replace_entry.connect_activate(move |_| {
        if let Some(search) = me.upgrade() {
            search.replace_current();
        }
    });
    let me = Rc::downgrade(&search);
    replace_btn.connect_clicked(move |_| {
        if let Some(search) = me.upgrade() {
            search.replace_current();
        }
    });
    let me = Rc::downgrade(&search);
    replace_all_btn.connect_clicked(move |_| {
        if let Some(search) = me.upgrade() {
            search.replace_all();
        }
    });
    // Escape in replace entry also closes the search bar.
    let replace_keys = gtk::EventControllerKey::new();
    replace_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let me = Rc::downgrade(&search);
    replace_keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape
            && let Some(search) = me.upgrade()
        {
            search.close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    replace_entry.add_controller(replace_keys);
    // Escape on one of the bar's buttons (the keyboard is on "Match case" after a click on it)
    // closes the bar too: the entries catch it themselves, the buttons let it through to here.
    let bar_keys = gtk::EventControllerKey::new();
    let me = Rc::downgrade(&search);
    bar_keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape
            && let Some(search) = me.upgrade()
        {
            search.close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    search.bar.add_controller(bar_keys);
    // Shift+Enter goes back; Escape closes. Caught before the entry sees them.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let me = Rc::downgrade(&search);
    keys.connect_key_pressed(move |_, key, _, state| {
        let Some(search) = me.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let enter = matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter);
        if enter && state.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
            search.run();
            if let Some(view) = search.view.upgrade() {
                view.search_prev();
            }
            glib::Propagation::Stop
        } else if key == gtk::gdk::Key::Escape {
            search.close();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    entry.add_controller(keys);

    for (button, forward) in [(&previous, false), (&next, true)] {
        let me = Rc::downgrade(&search);
        button.connect_clicked(move |_| {
            if let Some(view) = me.upgrade().and_then(|s| s.view.upgrade()) {
                if forward {
                    view.search_next();
                } else {
                    view.search_prev();
                }
            }
        });
    }
    search
}

/// One of the three choices in the view button's popover.
fn view_toggle(mode: ViewMode, label: &str) -> adw::Toggle {
    adw::Toggle::builder()
        .name(mode_name(mode))
        .icon_name(mode_icon(mode))
        .tooltip(label)
        .build()
}

/// The sizes in the zoom button's menu, in percent.
const ZOOMS: [&str; 7] = ["50", "75", "90", "100", "125", "150", "200"];

/// The button that shows the zoom, and its menu: fit the window, or one of `ZOOMS`. The
/// action behind the menu is `zoom.to`, with "fit" or the percent as its state.
fn zoom_menu() -> (gtk::MenuButton, gtk::Label, gio::SimpleAction) {
    let menu = gio::Menu::new();
    let fit = gio::Menu::new();
    let to_fit = gio::MenuItem::new(Some("Fit to Window"), Some("zoom.to::fit"));
    to_fit.set_attribute_value("accel", Some(&"<Control>0".to_variant()));
    fit.append_item(&to_fit);
    menu.append_section(None, &fit);
    let sizes = gio::Menu::new();
    for percent in ZOOMS {
        sizes.append(
            Some(&format!("{percent}%")),
            Some(&format!("zoom.to::{percent}")),
        );
    }
    menu.append_section(None, &sizes);

    // Room for "500%", so that the row does not move when the zoom changes.
    let label = gtk::Label::builder()
        .width_chars(4)
        .css_classes(["numeric"])
        .build();
    let button = gtk::MenuButton::builder()
        .child(&label)
        .always_show_arrow(true)
        .tooltip_text("Zoom")
        .menu_model(&menu)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Zoom")]);
    let action =
        gio::SimpleAction::new_stateful("to", Some(glib::VariantTy::STRING), &"fit".to_variant());
    let group = gio::SimpleActionGroup::new();
    group.add_action(&action);
    button.insert_action_group("zoom", Some(&group));
    (button, label, action)
}

/// Builds the reader's controls around `view`.
pub fn build(view: &Rc<PageView>) -> Rc<Reader> {
    // No bar floats over the pages, so nothing needs to be kept free below them.
    view.set_bottom_inset(0);

    // The header bar's start: back, the page grid and the side panel.
    let back = icon_button("go-previous-symbolic", "Library (Alt+Left)", "win.back");
    let panel = icon_toggle("sidebar-show-symbolic", "Side Panel (F9)");
    let organize_toggle = icon_toggle("view-app-grid-symbolic", "Organize Pages (Ctrl+Shift+O)");
    organize_toggle.set_action_name(Some("win.organize"));
    organize_toggle.set_focus_on_click(false);
    // The page being typed into keeps the keyboard when these are clicked.
    back.set_focus_on_click(false);
    panel.set_focus_on_click(false);

    // The end: save, save as, search, view, page selector (packed from the right edge inwards).
    let save = icon_button("document-save-symbolic", "Save (Ctrl+S)", "win.save");
    save.set_focus_on_click(false);
    let save_as = icon_button(
        "redsnout-save-as-symbolic",
        "Save As (Ctrl+Shift+S)",
        "win.save-as",
    );
    save_as.set_focus_on_click(false);
    let search_toggle = icon_toggle("edit-find-symbolic", "Search (Ctrl+F)");
    let replace_toggle = icon_toggle("edit-find-replace-symbolic", "Find and Replace (Ctrl+H)");

    let views = adw::ToggleGroup::new();
    views.add(view_toggle(ViewMode::Single, "Single page"));
    views.add(view_toggle(ViewMode::Double, "Two pages"));
    views.add(view_toggle(ViewMode::Scroll, "Scrolling"));
    let view_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .build();
    view_box.append(&views);
    let view_popover = gtk::Popover::builder().child(&view_box).build();
    let view_button = gtk::MenuButton::builder()
        .icon_name(mode_icon(ViewMode::Scroll))
        .tooltip_text("View")
        .popover(&view_popover)
        .build();
    view_button.update_property(&[gtk::accessible::Property::Label("View")]);

    let previous = page_button("go-up-symbolic", "Previous page");
    let next = page_button("go-down-symbolic", "Next page");
    let entry = gtk::Entry::builder()
        .input_purpose(gtk::InputPurpose::Digits)
        .width_chars(4)
        .max_width_chars(4)
        .max_length(9)
        .xalign(1.0)
        .valign(gtk::Align::Center)
        .tooltip_text("Go to page")
        .css_classes(["numeric"])
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Go to page")]);
    let total = gtk::Label::builder()
        .css_classes(["numeric", "dim-label"])
        .build();
    let page_box = gtk::Box::builder().spacing(6).build();
    for widget in [
        previous.upcast_ref::<gtk::Widget>(),
        entry.upcast_ref(),
        total.upcast_ref(),
        next.upcast_ref(),
    ] {
        page_box.append(widget);
    }

    let header = adw::HeaderBar::builder().show_back_button(false).build();
    for widget in [
        back.upcast_ref::<gtk::Widget>(),
        organize_toggle.upcast_ref(),
        panel.upcast_ref(),
    ] {
        header.pack_start(widget);
    }
    // Save As and Save sit in a box of their own, in a place kept for them in the header bar,
    // so that they can leave for the bottom bar and come back there (see `Reader::set_phone`).
    let save_box = gtk::Box::builder().spacing(6).build();
    save_box.append(&save_as);
    save_box.append(&save);
    let save_slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    save_slot.append(&save_box);
    for widget in [
        crate::mainmenu::button(true).upcast_ref::<gtk::Widget>(),
        save_slot.upcast_ref(),
        replace_toggle.upcast_ref(),
        search_toggle.upcast_ref(),
        view_button.upcast_ref(),
        page_box.upcast_ref(),
    ] {
        header.pack_end(widget);
    }

    let (zoom_button, zoom_label, zoom) = zoom_menu();

    let search = search_bar(view, &search_toggle, &replace_toggle);
    let search_bar = search.bar.clone();

    let sidebar = Sidebar::new(view);
    let split = adw::OverlaySplitView::builder()
        .sidebar(sidebar.widget())
        .content(view.widget())
        .show_sidebar(false)
        .collapsed(false)
        .min_sidebar_width(PANEL_WIDTH)
        .max_sidebar_width(PANEL_WIDTH)
        .enable_show_gesture(false)
        .enable_hide_gesture(false)
        .build();
    split
        .bind_property("show-sidebar", &panel, "active")
        .bidirectional()
        .sync_create()
        .build();
    // Whether the user wants the panel, from their clicks and F9. When the window gets wide
    // again after being narrow, the panel is as they left it: the split view showed it again
    // by itself, also after it had been closed.
    let panel_wanted = Rc::new(Cell::new(false));
    {
        let wanted = panel_wanted.clone();
        panel.connect_clicked(move |b| wanted.set(b.is_active()));
        let wanted = panel_wanted.clone();
        split.connect_collapsed_notify(move |split| {
            if split.is_collapsed() {
                return;
            }
            let (split, wanted) = (split.clone(), wanted.clone());
            glib::idle_add_local_once(move || {
                if !split.is_collapsed() {
                    split.set_show_sidebar(wanted.get());
                }
            });
        });
    }

    let bar = Rc::new(Bar {
        page_box,
        previous: previous.clone(),
        next: next.clone(),
        entry: entry.clone(),
        total,
        view_button,
        views: views.clone(),
        zoom_button,
        zoom_label,
        zoom,
        organizing: Cell::new(false),
        typing: Cell::new(false),
        syncing: Cell::new(false),
    });

    let me = Rc::downgrade(view);
    let bar_for_change = bar.clone();
    view.connect_view_change(move || {
        if let Some(view) = me.upgrade() {
            bar_for_change.refresh(&view);
        }
    });

    // Each button asks the page view; the view then tells the controls what changed.
    let click = |button: &gtk::Button, act: fn(&PageView)| {
        let me = Rc::downgrade(view);
        let bar = bar.clone();
        button.connect_clicked(move |_| {
            if let Some(view) = me.upgrade() {
                act(&view);
                bar.refresh(&view);
            }
        });
    };
    click(&previous, PageView::prev_page);
    click(&next, PageView::next_page);
    {
        let me = Rc::downgrade(view);
        let bar_for_zoom = bar.clone();
        bar.zoom.connect_activate(move |_, value| {
            if let Some(view) = me.upgrade()
                && let Some(value) = value.and_then(|v| v.get::<String>())
            {
                match value.parse::<f64>() {
                    Ok(percent) => view.zoom_to(percent / 100.0),
                    Err(_) => view.zoom_fit(),
                }
                bar_for_zoom.refresh(&view);
            }
        });
    }
    {
        let me = Rc::downgrade(view);
        let bar = bar.clone();
        let popover = view_popover.clone();
        views.connect_active_name_notify(move |group| {
            if bar.syncing.get() {
                return;
            }
            if let (Some(name), Some(view)) = (group.active_name(), me.upgrade()) {
                view.set_view_mode(mode_from_name(&name));
                bar.refresh(&view);
                popover.popdown();
                // The closed popover gives the focus back to the View button; the caret is on
                // the page, and the keys go there.
                glib::idle_add_local_once(move || view.keep_focus());
            }
        });
    }

    // The page entry: Enter goes to the page; it shows the current page whenever the
    // keyboard is not in it.
    {
        let me = Rc::downgrade(view);
        let bar_for_entry = bar.clone();
        entry.connect_activate(move |entry| {
            let Some(view) = me.upgrade() else {
                return;
            };
            let labels = view.page_labels();
            let labelled = labels.as_ref().and_then(|l| typed_label(&entry.text(), l));
            if let Some(page) = labelled.or_else(|| typed_page(&entry.text(), view.page_count())) {
                view.go_to_page(page);
                let label = labels.and_then(|l| l.into_iter().nth(page));
                entry.set_text(&label.unwrap_or_else(|| (page + 1).to_string()));
                entry.select_region(0, -1);
                bar_for_entry.refresh(&view);
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let bar_enter = bar.clone();
        focus.connect_enter(move |_| bar_enter.typing.set(true));
        let me = Rc::downgrade(view);
        let bar_leave = bar.clone();
        focus.connect_leave(move |_| {
            bar_leave.typing.set(false);
            if let Some(view) = me.upgrade() {
                bar_leave.refresh(&view);
            }
        });
        entry.add_controller(focus);
    }
    bar.refresh(view);
    let bottom = gtk::ActionBar::new();
    let organize = Organize::new(view);
    let stack = gtk::Stack::new();
    stack.add_named(&split, Some("read"));
    stack.add_named(organize.widget(), Some("organize"));
    Rc::new(Reader {
        movable: Movable {
            page_box: bar.page_box.clone(),
            view_button: bar.view_button.clone(),
            save_box: save_box.clone(),
            save_slot: save_slot.clone(),
        },
        compact: Cell::new(false),
        phone: Cell::new(false),
        bottom,
        header,
        search_bar,
        split,
        stack,
        organize,
        panel,
        panel_wanted,
        back,
        search_toggle,
        replace_toggle,
        sidebar,
        search,
        bar,
        view_box,
        view: view.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_reader_says_a_button_without_its_keys() {
        assert_eq!(spoken("Bold (Ctrl+B)"), "Bold");
        assert_eq!(spoken("Side Panel (F9)"), "Side Panel");
        assert_eq!(spoken("Library (Alt+Left)"), "Library");
        assert_eq!(spoken("Select objects"), "Select objects");
        assert_eq!(spoken("Fit (the page)"), "Fit (the page)");
    }

    #[test]
    fn typed_pages_count_from_one_and_are_clamped() {
        assert_eq!(typed_page("150", 194), Some(149));
        assert_eq!(typed_page(" 7 ", 194), Some(6));
        assert_eq!(typed_page("1", 194), Some(0));
        assert_eq!(typed_page("0", 194), Some(0));
        assert_eq!(typed_page("194", 194), Some(193));
        assert_eq!(typed_page("9999", 194), Some(193));
        assert_eq!(typed_page("99999999999999999999999", 194), Some(193));
    }

    #[test]
    fn a_documents_own_page_numbers_are_shown_and_found() {
        assert_eq!(total_text(3, 162, false), "/ 162");
        assert_eq!(total_text(3, 162, true), "(4 of 162)");
        let labels = ["i", "ii", "I", "1", "A-2"].map(str::to_owned);
        assert_eq!(typed_label("ii", &labels), Some(1));
        assert_eq!(typed_label(" I ", &labels), Some(2));
        assert_eq!(typed_label("a-2", &labels), Some(4));
        assert_eq!(typed_label("1", &labels), Some(3));
        assert_eq!(typed_label("7", &labels), None);
    }

    #[test]
    fn typed_text_that_is_not_a_number_is_ignored() {
        assert_eq!(typed_page("", 10), None);
        assert_eq!(typed_page("abc", 10), None);
        assert_eq!(typed_page("-3", 10), None);
        assert_eq!(typed_page("4.5", 10), None);
        assert_eq!(typed_page("1 2", 10), None);
    }

    #[test]
    fn the_arrows_grey_out_at_the_ends() {
        assert_eq!(can_turn(0, 10, ViewMode::Single), (false, true));
        assert_eq!(can_turn(5, 10, ViewMode::Single), (true, true));
        assert_eq!(can_turn(9, 10, ViewMode::Single), (true, false));
        assert_eq!(can_turn(0, 1, ViewMode::Scroll), (false, false));
        // Double: the last spread is pages 9 and 10 (index 8), or an odd last page alone.
        assert_eq!(can_turn(6, 10, ViewMode::Double), (true, true));
        assert_eq!(can_turn(8, 10, ViewMode::Double), (true, false));
        assert_eq!(can_turn(8, 9, ViewMode::Double), (true, false));
        assert_eq!(can_turn(0, 2, ViewMode::Double), (false, false));
    }

    #[test]
    fn the_counter_shows_the_place_among_the_matches() {
        assert_eq!(counter_text(0, None, false), "0 / 0");
        assert_eq!(counter_text(0, Some(0), false), "0 / 0");
        assert_eq!(counter_text(49, Some(2), false), "3 / 49");
        assert_eq!(counter_text(737, Some(0), false), "1 / 737");
        assert_eq!(counter_text(5, None, false), "0 / 5");
        assert_eq!(counter_text(5, Some(0), true), "1 / 5…");
        assert_eq!(counter_text(0, None, true), "0 / 0…");
    }

    #[test]
    fn view_names_round_trip() {
        for mode in [ViewMode::Scroll, ViewMode::Single, ViewMode::Double] {
            assert_eq!(mode_from_name(mode_name(mode)), mode);
        }
        assert_eq!(mode_from_name("junk"), ViewMode::Scroll);
    }
}
