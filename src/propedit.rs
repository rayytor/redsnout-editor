//! The property editor of the library's preview card: every property of a document that the
//! library can change, in the card's side panel (no window, no dialog), and the rules that turn
//! what was typed into a `Draft` (the changes to the PDF, the tags, the cover and the
//! collections).
//!
//! The editor is two widgets that the card puts in its panel in place of the read-only view:
//! a small fixed `header` (the title, Cancel and Save) and, below it, one scrolling `body`
//! with everything else. The PDF is written by the engine on a background thread
//! (`props::save`); tags, cover and collections go to the settings once that worked.
//!
//! Use: `Form::new` with what it starts from, what it may change and what to do when it is
//! over; put `header()` and `body()` in the panel; tell it which page the card shows with
//! `set_page`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::preview::Hooks;
use crate::props::{self, Bookmark, Changes, PasswordChange, Passwords, Properties};
use crate::settings::{CoverChoice, Settings};

/// The most bookmark rows the editor lists; a longer outline is cut and says so.
const MOST_BOOKMARKS: usize = 300;
/// The most unused tags offered below the tag entry.
const MOST_SUGGESTIONS: usize = 5;
/// How tall the subject box is, in pixels (three lines).
const SUBJECT_HEIGHT: i32 = 72;

/// What the editor starts from.
pub struct Start {
    pub path: PathBuf,
    /// What the library calls the document (shown while the title is empty).
    pub name: String,
    pub properties: Properties,
    pub tags: Vec<String>,
    /// Every tag used anywhere, for suggestions.
    pub known_tags: Vec<String>,
    pub cover: CoverChoice,
    /// The page the card shows (from 0).
    pub page: usize,
    /// Every collection, and whether the document is in it.
    pub collections: Vec<(String, bool)>,
}

/// What the editor may change and tell.
pub struct Env {
    pub settings: Rc<RefCell<Settings>>,
    pub passwords: Passwords,
    pub hooks: Rc<Hooks>,
}

/// How the editing ended.
pub enum Done {
    Cancelled,
    /// Saved; what the document has now.
    Saved(Box<Draft>),
}

/// What a Save does.
pub struct Draft {
    pub changes: Changes,
    pub tags: Vec<String>,
    pub cover: CoverChoice,
    /// The title the document will have afterwards (`None`: it has none).
    pub title: Option<String>,
    pub password: PasswordChange,
    /// Every collection and whether the document is in it afterwards.
    pub collections: Vec<(String, bool)>,
    /// The properties of the document afterwards (its bookmarks are as they were).
    pub after: Properties,
}

/// Why nothing can be saved yet.
enum Invalid {
    /// The date is wrong; the date field says so itself.
    Date,
    /// Anything else; the notice at the top says so.
    Other(String),
}

struct BookmarkRow {
    /// The bookmark as the file has it; `None` for one added here.
    original: Option<Bookmark>,
    /// The page of a bookmark added here.
    page: usize,
    row: adw::EntryRow,
    trash: gtk::ToggleButton,
    /// An added bookmark taken back out again.
    dropped: Cell<bool>,
}

pub struct Form {
    env: Env,
    start: Start,
    done: Box<dyn Fn(Done)>,
    /// The page the card shows (from 0).
    page: Cell<usize>,

    header: gtk::Box,
    body: gtk::ScrolledWindow,
    content: gtk::Box,
    problem: gtk::Label,
    save: gtk::Button,
    save_stack: gtk::Stack,
    cancel: gtk::Button,

    cover: RefCell<CoverChoice>,
    cover_row: adw::ExpanderRow,
    use_page: gtk::Button,

    title: gtk::Entry,
    author: gtk::Entry,
    keywords: gtk::Entry,
    date: gtk::Entry,
    date_error: gtk::Label,
    subject: gtk::TextView,

    tags: RefCell<Vec<String>>,
    chips: adw::WrapBox,
    tag_entry: gtk::Entry,
    suggestions: adw::WrapBox,

    collections: Vec<(String, gtk::CheckButton)>,

    expander: adw::ExpanderRow,
    bookmarks: RefCell<Vec<Rc<BookmarkRow>>>,
    bookmarks_built: Cell<bool>,
    add_bookmark: adw::EntryRow,

    password: RefCell<PasswordChange>,
    password_row: adw::ExpanderRow,
    password_button: gtk::Button,

    saving: Cell<bool>,
    dirty: Cell<bool>,
    me: Weak<Form>,
}

/// The subject as the box holds it: line ends unified, each line's end trimmed, the whole
/// trimmed.
pub fn tidy_multiline(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// A one-line property as it is stored: whitespace runs become one space.
pub fn tidy_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words for the cover line.
pub fn cover_words(cover: &CoverChoice) -> String {
    match cover {
        CoverChoice::First => "First page".to_string(),
        CoverChoice::Page(n) => format!("Page {}", n + 1),
        CoverChoice::Image(p) => format!(
            "Picture: {}",
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            )
        ),
    }
}

/// "3 bookmarks".
pub fn bookmark_count(n: usize) -> String {
    match n {
        0 => "No bookmarks".to_string(),
        1 => "1 bookmark".to_string(),
        n => format!("{n} bookmarks"),
    }
}

/// The page picked as the cover, counted from 0: page 1 is the same as the first page.
fn cover_of_page(page: usize) -> CoverChoice {
    if page == 0 {
        CoverChoice::First
    } else {
        CoverChoice::Page(page)
    }
}

/// Empties an entry row that has a tick button, and takes the tick away until the next typing.
fn clear_row(row: &adw::EntryRow) {
    row.set_text("");
    row.set_show_apply_button(false);
    row.set_show_apply_button(true);
}

fn plain_button(label: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .label(label)
        .tooltip_text(tooltip)
        .build();
    b.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    b
}

fn icon_button(icon: &str, tooltip: &str, classes: &[&str]) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(classes.iter().map(|c| (*c).to_string()).collect::<Vec<_>>())
        .build();
    b.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    b
}

fn wrap_box() -> adw::WrapBox {
    adw::WrapBox::builder()
        .child_spacing(6)
        .line_spacing(6)
        .build()
}

/// A one-line text field with a name for screen readers.
fn entry(text: &str, name: &str) -> gtk::Entry {
    let e = gtk::Entry::builder().text(text).hexpand(true).build();
    e.update_property(&[gtk::accessible::Property::Label(name)]);
    e
}

/// A quiet labelled field: a small dim name above the control, like the card's read-only rows.
fn field(label: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let b = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    b.append(
        &gtk::Label::builder()
            .label(label)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    b.append(control);
    b
}

/// A row of an expander that holds one widget with some room around it.
fn padded(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let b = gtk::Box::builder()
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(12)
        .margin_end(12)
        .build();
    b.append(child);
    b
}

impl Form {
    /// Makes the editor. `done` is called once, when it is cancelled or saved.
    pub fn new(start: Start, env: Env, done: impl Fn(Done) + 'static) -> Rc<Form> {
        let p = &start.properties;

        // ---- The fixed header: the title, Cancel and Save. ----
        let title = entry(p.title.as_deref().unwrap_or(""), "Title");
        title.set_placeholder_text(Some(&start.name));
        title.add_css_class("title-4");
        let cancel = icon_button("window-close-symbolic", "Cancel", &["flat", "circular"]);
        let save = icon_button(
            "object-select-symbolic",
            "Save",
            &["suggested-action", "circular"],
        );
        save.set_sensitive(false);
        let spinner = gtk::Spinner::builder()
            .spinning(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        spinner.update_property(&[gtk::accessible::Property::Label("Saving")]);
        let save_stack = gtk::Stack::builder()
            .hhomogeneous(true)
            .vhomogeneous(true)
            .valign(gtk::Align::Center)
            .build();
        save_stack.add_named(&save, Some("save"));
        save_stack.add_named(&spinner, Some("busy"));
        let header = gtk::Box::builder()
            .spacing(6)
            .margin_top(12)
            .margin_bottom(8)
            .margin_start(14)
            .margin_end(14)
            .build();
        header.append(&title);
        header.append(&cancel);
        header.append(&save_stack);

        // ---- Details. ----
        let author = entry(p.author.as_deref().unwrap_or(""), "Author");
        author.set_placeholder_text(Some("Several authors, separated by commas"));
        let keywords = entry(p.keywords.as_deref().unwrap_or(""), "Keywords");
        let date = entry(
            &p.date.map(props::show_date).unwrap_or_default(),
            "Publication date",
        );
        date.set_placeholder_text(Some("2019, 2019-05 or 2019-05-17"));
        let date_error = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(1)
            .visible(false)
            .css_classes(["caption", "error"])
            .build();
        let date_field = field("Publication date", &date);
        date_field.append(&date_error);
        let subject = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(7)
            .bottom_margin(7)
            .left_margin(9)
            .right_margin(9)
            .css_classes(["plain-text"])
            .build();
        subject
            .buffer()
            .set_text(&tidy_multiline(p.subject.as_deref().unwrap_or("")));
        subject.update_property(&[gtk::accessible::Property::Label("Subject")]);
        let subject_box = gtk::ScrolledWindow::builder()
            .child(&subject)
            .min_content_height(SUBJECT_HEIGHT)
            .max_content_height(SUBJECT_HEIGHT)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        // Looks like the entries around it: the same fill and shape, and a ring on focus.
        subject_box.add_css_class("subject-field");

        // ---- Tags. ----
        let chips = wrap_box();
        let tag_entry = entry("", "Add a tag");
        tag_entry.set_placeholder_text(Some("Add a tag"));
        let suggestions = wrap_box();
        let tags_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        tags_inner.append(&chips);
        tags_inner.append(&tag_entry);
        tags_inner.append(&suggestions);

        // ---- Collections. ----
        let collections: Vec<(String, gtk::CheckButton)> = start
            .collections
            .iter()
            .map(|(name, member)| {
                let check = gtk::CheckButton::builder()
                    .label(name)
                    .active(*member)
                    .build();
                (name.clone(), check)
            })
            .collect();
        let collections_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        for (_, check) in &collections {
            collections_inner.append(check);
        }

        // ---- The three disclosure rows. ----
        let use_page = plain_button("Use Page 1", "Use the page shown as the cover");
        let choose = plain_button("Choose Picture…", "Choose a picture file as the cover");
        let reset = plain_button("Reset", "Use the first page as the cover");
        let cover_buttons = wrap_box();
        for b in [&use_page, &choose, &reset] {
            cover_buttons.append(b);
        }
        let cover_row = adw::ExpanderRow::builder()
            .title("Cover")
            .subtitle(cover_words(&start.cover))
            .build();
        cover_row.add_row(&padded(&cover_buttons));

        let expander = adw::ExpanderRow::builder()
            .title("Bookmarks")
            .subtitle(bookmark_count(p.bookmarks.len()))
            .build();
        let add_bookmark = adw::EntryRow::builder()
            .title("Add a bookmark")
            .show_apply_button(true)
            .build();
        expander.add_row(&add_bookmark);

        let password_button = gtk::Button::builder().build();
        let password_row = adw::ExpanderRow::builder().title("Password").build();
        password_row.add_row(&padded(&password_button));

        let disclosure = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        disclosure.append(&cover_row);
        disclosure.append(&expander);
        disclosure.append(&password_row);

        // ---- The one scrolling column. ----
        let problem = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(1)
            .visible(false)
            .css_classes(["error"])
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(14)
            .margin_top(4)
            .margin_bottom(16)
            .margin_start(14)
            .margin_end(14)
            .build();
        content.append(&problem);
        content.append(&field("Author", &author));
        content.append(&field("Subject", &subject_box));
        content.append(&field("Keywords", &keywords));
        content.append(&date_field);
        content.append(&field("Tags", &tags_inner));
        if !collections.is_empty() {
            content.append(&field("Collections", &collections_inner));
        }
        content.append(&disclosure);
        let body = gtk::ScrolledWindow::builder()
            .child(&content)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(false)
            .propagate_natural_width(false)
            .overlay_scrolling(true)
            .vexpand(true)
            .build();

        let tags = start.tags.clone();
        let form = Rc::new_cyclic(|me| Form {
            env,
            page: Cell::new(start.page.min(start.properties.pages.saturating_sub(1))),
            done: Box::new(done),
            header,
            body,
            content,
            problem,
            save,
            save_stack,
            cancel,
            cover: RefCell::new(start.cover.clone()),
            cover_row,
            use_page,
            title,
            author,
            keywords,
            date,
            date_error,
            subject,
            tags: RefCell::new(tags),
            chips,
            tag_entry,
            suggestions,
            collections,
            expander,
            bookmarks: RefCell::new(Vec::new()),
            bookmarks_built: Cell::new(false),
            add_bookmark,
            password: RefCell::new(PasswordChange::Keep),
            password_row,
            password_button,
            saving: Cell::new(false),
            dirty: Cell::new(false),
            start,
            me: me.clone(),
        });
        form.connect(&choose, &reset);
        form.refresh_tags();
        form.refresh_cover();
        form.refresh_page();
        form.refresh_password();
        form.refresh();
        form
    }

    /// The fixed top of the editor: the title, Cancel and Save.
    pub fn header(&self) -> &gtk::Box {
        &self.header
    }

    /// The scrolling rest of the editor.
    pub fn body(&self) -> &gtk::ScrolledWindow {
        &self.body
    }

    /// Puts the cursor in the title field, at its end, with nothing selected (so that typing
    /// does not replace the title by accident).
    pub fn focus(&self) {
        let title = self.title.clone();
        glib::idle_add_local_once(move || {
            title.grab_focus_without_selecting();
            title.select_region(-1, -1);
            title.set_position(0);
        });
    }

    /// The card shows another page: the cover button and the new bookmark follow.
    pub fn set_page(&self, page: usize) {
        self.page.set(page);
        self.refresh_page();
    }

    /// Hooks every control up.
    fn connect(&self, choose: &gtk::Button, reset: &gtk::Button) {
        let me = self.me.clone();
        let call = move |f: fn(&Form)| {
            let me = me.clone();
            move || {
                if let Some(form) = me.upgrade() {
                    f(&form);
                }
            }
        };
        // Whatever is typed or ticked may make Save possible.
        for e in [&self.title, &self.author, &self.keywords] {
            let go = call(Form::refresh);
            e.connect_changed(move |_| go());
        }
        let go = call(Form::on_date_changed);
        self.date.connect_changed(move |_| go());
        let go = call(Form::refresh);
        self.subject.buffer().connect_changed(move |_| go());
        for (_, check) in &self.collections {
            let go = call(Form::refresh);
            check.connect_active_notify(move |_| go());
        }
        // Buttons.
        let go = call(Form::save);
        self.save.connect_clicked(move |_| go());
        let go = call(Form::escape);
        self.cancel.connect_clicked(move |_| go());
        let go = call(Form::use_this_page);
        self.use_page.connect_clicked(move |_| go());
        let go = call(Form::choose_picture);
        choose.connect_clicked(move |_| go());
        let go = call(Form::reset_cover);
        reset.connect_clicked(move |_| go());
        // Tags: Enter adds what was typed; a comma does too.
        let go = call(Form::take_typed_tags);
        self.tag_entry.connect_activate(move |_| go());
        let me = self.me.clone();
        self.tag_entry.connect_changed(move |e| {
            if let (true, Some(f)) = (e.text().contains(','), me.upgrade()) {
                f.take_typed_tags();
            }
        });
        // Bookmarks: the list is built when it is first opened.
        let go = call(Form::build_bookmarks);
        self.expander.connect_expanded_notify(move |e| {
            if e.is_expanded() {
                go();
            }
        });
        let go = call(Form::add_new_bookmark);
        self.add_bookmark.connect_apply(move |_| go());
        let go = call(Form::add_new_bookmark);
        self.add_bookmark.connect_entry_activated(move |_| go());
        // Password.
        let go = call(Form::password_pressed);
        self.password_button.connect_clicked(move |_| go());
    }

    // ---- State of the buttons ----

    /// Save can be pressed when something changed and everything typed is valid.
    fn refresh(&self) {
        if self.saving.get() {
            return;
        }
        let (dirty, valid) = match self.evaluate() {
            Ok(draft) => (self.differs(&draft), true),
            Err(Invalid::Date) => {
                self.problem.set_visible(false);
                (true, false)
            }
            Err(Invalid::Other(text)) => {
                self.show_problem(&text);
                (true, false)
            }
        };
        if valid {
            self.problem.set_visible(false);
        }
        self.dirty.set(dirty);
        self.save.set_sensitive(dirty && valid);
    }

    /// Whether the draft is more than what the document has now.
    fn differs(&self, draft: &Draft) -> bool {
        !draft.changes.is_empty()
            || draft.tags != self.start.tags
            || draft.cover != self.start.cover
            || draft.collections != self.start.collections
    }

    fn show_problem(&self, text: &str) {
        self.problem.set_label(text);
        self.problem.set_visible(true);
        // It is at the top of the column: bring it into view.
        self.body.vadjustment().set_value(0.0);
    }

    /// While a save runs nothing can be pressed or typed.
    fn set_busy(&self, busy: bool) {
        self.saving.set(busy);
        self.content.set_sensitive(!busy);
        self.title.set_sensitive(!busy);
        self.cancel.set_sensitive(!busy);
        self.save_stack
            .set_visible_child_name(if busy { "busy" } else { "save" });
    }

    // ---- Closing ----

    /// Cancel or Escape: leaves at once, or asks first when something would be lost.
    pub fn escape(&self) {
        if self.saving.get() {
            return;
        }
        if !self.dirty.get() {
            (self.done)(Done::Cancelled);
            return;
        }
        let alert = adw::AlertDialog::new(
            Some("Discard Changes?"),
            Some("The changes to the properties have not been saved."),
        );
        alert.add_responses(&[("keep", "Keep Editing"), ("discard", "Discard")]);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        let me = self.me.clone();
        alert.choose(
            Some(&self.header),
            None::<&gio::Cancellable>,
            move |response| {
                if let (true, Some(f)) = (response == "discard", me.upgrade()) {
                    (f.done)(Done::Cancelled);
                }
            },
        );
    }

    // ---- Cover ----

    fn set_cover(&self, cover: CoverChoice) {
        *self.cover.borrow_mut() = cover;
        self.refresh_cover();
        self.refresh();
    }

    fn refresh_cover(&self) {
        self.cover_row
            .set_subtitle(&glib::markup_escape_text(&cover_words(
                &self.cover.borrow(),
            )));
    }

    fn use_this_page(&self) {
        self.set_cover(cover_of_page(self.page.get()));
    }

    fn reset_cover(&self) {
        self.set_cover(CoverChoice::First);
    }

    /// The page the card shows changed: the cover button and the bookmark entry say which.
    fn refresh_page(&self) {
        let n = self.page.get() + 1;
        self.use_page.set_label(&format!("Use Page {n}"));
        self.use_page
            .set_tooltip_text(Some(&format!("Use page {n} as the cover")));
        self.add_bookmark
            .set_title(&format!("Add a bookmark for page {n}"));
    }

    fn choose_picture(&self) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Pictures"));
        filter.add_mime_type("image/png");
        filter.add_mime_type("image/jpeg");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Choose a Cover Picture")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let parent = self.header.root().and_downcast::<gtk::Window>();
        let me = self.me.clone();
        dialog.open(parent.as_ref(), None::<&gio::Cancellable>, move |result| {
            if let (Ok(file), Some(f)) = (result, me.upgrade())
                && let Some(path) = file.path()
            {
                // A file that is no picture is refused here, not discovered on the cover.
                match gtk::gdk::Texture::from_filename(&path) {
                    Ok(_) => f.set_cover(CoverChoice::Image(path)),
                    Err(e) => f.show_problem(&format!("That file cannot be used as a cover: {e}")),
                }
            }
        });
    }

    // ---- Tags ----

    fn take_typed_tags(&self) {
        let text = self.tag_entry.text().to_string();
        self.tag_entry.set_text("");
        if props::add_tags(&mut self.tags.borrow_mut(), &text) {
            self.refresh_tags();
            self.refresh();
        }
    }

    fn refresh_tags(&self) {
        self.chips.remove_all();
        let tags = self.tags.borrow().clone();
        for tag in &tags {
            let label = gtk::Label::builder()
                .label(tag)
                .max_width_chars(24)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let cross = gtk::Image::from_icon_name("window-close-symbolic");
            let inner = gtk::Box::builder().spacing(6).build();
            inner.append(&label);
            inner.append(&cross);
            let chip = gtk::Button::builder()
                .child(&inner)
                .css_classes(["tag-chip"])
                .tooltip_text(format!("Remove the tag {tag}"))
                .build();
            chip.update_property(&[gtk::accessible::Property::Label(&format!(
                "Remove the tag {tag}"
            ))]);
            let me = self.me.clone();
            let tag = tag.clone();
            chip.connect_clicked(move |_| {
                if let Some(f) = me.upgrade() {
                    f.tags.borrow_mut().retain(|t| *t != tag);
                    f.refresh_tags();
                    f.refresh();
                }
            });
            self.chips.append(&chip);
        }
        self.chips.set_visible(!tags.is_empty());
        // Tags used elsewhere that this document does not have yet.
        self.suggestions.remove_all();
        let offered: Vec<&String> = self
            .start
            .known_tags
            .iter()
            .filter(|k| !tags.iter().any(|t| t.to_lowercase() == k.to_lowercase()))
            .take(MOST_SUGGESTIONS)
            .collect();
        for tag in &offered {
            let b = gtk::Button::builder()
                .label(format!("+ {tag}"))
                .css_classes(["tag-chip"])
                .tooltip_text(format!("Add the tag {tag}"))
                .build();
            b.update_property(&[gtk::accessible::Property::Label(&format!(
                "Add the tag {tag}"
            ))]);
            let me = self.me.clone();
            let tag = (*tag).clone();
            b.connect_clicked(move |_| {
                if let Some(f) = me.upgrade() {
                    props::add_tags(&mut f.tags.borrow_mut(), &tag);
                    f.refresh_tags();
                    f.refresh();
                }
            });
            self.suggestions.append(&b);
        }
        self.suggestions.set_visible(!offered.is_empty());
    }

    // ---- Date ----

    fn on_date_changed(&self) {
        self.check_date();
        self.refresh();
    }

    fn check_date(&self) -> Option<Option<props::Date>> {
        let text = self.date.text();
        let text = text.trim();
        if text.is_empty() {
            self.date.remove_css_class("error");
            self.date_error.set_visible(false);
            return Some(None);
        }
        match props::parse_date(text) {
            Ok(d) => {
                self.date.remove_css_class("error");
                self.date_error.set_visible(false);
                Some(Some(d))
            }
            Err(e) => {
                self.date.add_css_class("error");
                self.date_error.set_label(&e);
                self.date_error.set_visible(true);
                None
            }
        }
    }

    // ---- Bookmarks ----

    /// Makes the rows of the bookmarks the file has (when the list is first opened).
    fn build_bookmarks(&self) {
        if self.bookmarks_built.replace(true) {
            return;
        }
        let all = &self.start.properties.bookmarks;
        for b in all.iter().take(MOST_BOOKMARKS) {
            self.push_bookmark(Some(b.clone()), b.title.clone(), b.page.unwrap_or(0));
        }
        if all.len() > MOST_BOOKMARKS {
            let note = adw::ActionRow::builder()
                .title(format!(
                    "{} more bookmarks are not listed here.",
                    all.len() - MOST_BOOKMARKS
                ))
                .activatable(false)
                .css_classes(["dim-label"])
                .build();
            self.expander.add_row(&note);
        }
        if all.is_empty() {
            let note = adw::ActionRow::builder()
                .title("This document has no bookmarks.")
                .activatable(false)
                .css_classes(["dim-label"])
                .build();
            self.expander.add_row(&note);
        }
    }

    fn push_bookmark(&self, original: Option<Bookmark>, title: String, page: usize) {
        let depth = original.as_ref().map_or(0, |b| b.path.len() - 1);
        let row = adw::EntryRow::builder()
            .title(format!("Page {}", page + 1))
            .text(&title)
            .build();
        if depth > 0 {
            row.add_prefix(&gtk::Box::builder().width_request(12 * depth as i32).build());
        }
        let trash = gtk::ToggleButton::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .tooltip_text("Delete this bookmark")
            .build();
        trash.update_property(&[gtk::accessible::Property::Label("Delete this bookmark")]);
        row.add_suffix(&trash);
        self.expander.add_row(&row);
        let item = Rc::new(BookmarkRow {
            original,
            page,
            row,
            trash,
            dropped: Cell::new(false),
        });
        let me = self.me.clone();
        item.row.connect_changed(move |_| {
            if let Some(f) = me.upgrade() {
                f.refresh();
            }
        });
        let weak = Rc::downgrade(&item);
        let me = self.me.clone();
        item.trash.connect_toggled(move |t| {
            let Some(item) = weak.upgrade() else { return };
            if item.original.is_none() {
                // A bookmark added here is simply taken out again.
                item.dropped.set(true);
                item.row.set_visible(false);
            } else {
                item.row.set_sensitive(!t.is_active());
                item.row.set_opacity(if t.is_active() { 0.5 } else { 1.0 });
            }
            if let Some(f) = me.upgrade() {
                f.refresh_bookmark_count();
                f.refresh();
            }
        });
        self.bookmarks.borrow_mut().push(item);
    }

    /// "N bookmarks": those the file has (not deleted here) and those added here.
    fn refresh_bookmark_count(&self) {
        let start = self.start.properties.bookmarks.len();
        let rows = self.bookmarks.borrow();
        let count = if self.bookmarks_built.get() {
            let listed = start.min(MOST_BOOKMARKS);
            let kept = rows
                .iter()
                .filter(|r| match &r.original {
                    Some(_) => !r.trash.is_active(),
                    None => !r.dropped.get(),
                })
                .count();
            kept + (start - listed)
        } else {
            start
        };
        self.expander.set_subtitle(&bookmark_count(count));
    }

    fn add_new_bookmark(&self) {
        let title = tidy_line(&self.add_bookmark.text());
        if title.is_empty() {
            self.add_bookmark.grab_focus();
            return;
        }
        clear_row(&self.add_bookmark);
        // The existing ones come first, then this one.
        self.build_bookmarks();
        self.push_bookmark(None, title, self.page.get());
        self.expander.set_expanded(true);
        self.refresh_bookmark_count();
        self.refresh();
        // The new row is at the end of the list: take the focus there, so that it is seen.
        if let Some(item) = self.bookmarks.borrow().last() {
            let row = item.row.clone();
            glib::idle_add_local_once(move || {
                row.grab_focus();
            });
        }
    }

    // ---- Password ----

    fn refresh_password(&self) {
        let protected = self.start.properties.protected;
        let (text, label, tip) = match (&*self.password.borrow(), protected) {
            (PasswordChange::Keep, false) => (
                "None",
                "Set Password…",
                "Protect the document with a password",
            ),
            (PasswordChange::Keep, true) => (
                "Protected",
                "Remove Password",
                "Remove the password from the document",
            ),
            (PasswordChange::Set(_), _) => (
                "Will be set when you save",
                "Undo",
                "Do not set the password",
            ),
            (PasswordChange::Remove, _) => {
                ("Will be removed when you save", "Undo", "Keep the password")
            }
        };
        self.password_row.set_subtitle(text);
        self.password_button.set_label(label);
        self.password_button.set_tooltip_text(Some(tip));
        self.password_button
            .update_property(&[gtk::accessible::Property::Label(tip)]);
    }

    fn password_pressed(&self) {
        let protected = self.start.properties.protected;
        let current = self.password.borrow().clone();
        match (current, protected) {
            (PasswordChange::Keep, false) => self.ask_new_password(None),
            (PasswordChange::Keep, true) => {
                *self.password.borrow_mut() = PasswordChange::Remove;
                self.refresh_password();
                self.refresh();
            }
            _ => {
                *self.password.borrow_mut() = PasswordChange::Keep;
                self.refresh_password();
                self.refresh();
            }
        }
    }

    /// The small dialog with a password and its repeat. A mismatch asks again.
    fn ask_new_password(&self, problem: Option<&str>) {
        let dialog = adw::AlertDialog::new(
            Some("Set a Password"),
            Some(
                problem.unwrap_or("The document will ask for this password whenever it is opened."),
            ),
        );
        let first = gtk::PasswordEntry::builder()
            .show_peek_icon(true)
            .placeholder_text("Password")
            .activates_default(false)
            .build();
        first.update_property(&[gtk::accessible::Property::Label("Password")]);
        let again = gtk::PasswordEntry::builder()
            .placeholder_text("Repeat the password")
            .activates_default(true)
            .build();
        again.update_property(&[gtk::accessible::Property::Label("Repeat the password")]);
        let inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        inner.append(&first);
        inner.append(&again);
        dialog.set_extra_child(Some(&inner));
        dialog.add_responses(&[("cancel", "Cancel"), ("set", "Set Password")]);
        dialog.set_response_appearance("set", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("set"));
        dialog.set_close_response("cancel");
        let me = self.me.clone();
        let focus = first.clone();
        glib::idle_add_local_once(move || {
            focus.grab_focus();
        });
        dialog.choose(
            Some(&self.header),
            None::<&gio::Cancellable>,
            move |response| {
                let Some(f) = me.upgrade() else { return };
                if response != "set" {
                    return;
                }
                let (a, b) = (first.text().to_string(), again.text().to_string());
                if a.is_empty() {
                    f.ask_new_password(Some("The password cannot be empty."));
                } else if a != b {
                    f.ask_new_password(Some("The two passwords are not the same."));
                } else {
                    *f.password.borrow_mut() = PasswordChange::Set(a);
                    f.refresh_password();
                    f.refresh();
                }
            },
        );
    }

    // ---- The result ----

    /// What a Save would do, or what is wrong with what was typed.
    fn evaluate(&self) -> Result<Draft, Invalid> {
        let start = &self.start.properties;
        let mut changes = Changes::default();
        let mut after = start.clone();
        let mut push = |key: &'static str, new: String, old: Option<&str>| {
            if new != old.unwrap_or("") {
                changes.info.push((key, new));
            }
        };
        let title = tidy_line(&self.title.text());
        push("Title", title.clone(), start.title.as_deref());
        after.title = (!title.is_empty()).then(|| title.clone());
        let author = props::tidy_list(&self.author.text());
        push(
            "Author",
            author.clone(),
            start.author.as_deref().map(props::tidy_list).as_deref(),
        );
        after.author = (!author.is_empty()).then_some(author);
        let buffer = self.subject.buffer();
        let subject = tidy_multiline(
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .as_str(),
        );
        push(
            "Subject",
            subject.clone(),
            start.subject.as_deref().map(tidy_multiline).as_deref(),
        );
        after.subject = (!subject.is_empty()).then_some(subject);
        let keywords = props::tidy_list(&self.keywords.text());
        push(
            "Keywords",
            keywords.clone(),
            start.keywords.as_deref().map(props::tidy_list).as_deref(),
        );
        after.keywords = (!keywords.is_empty()).then_some(keywords);
        let Some(date) = self.check_date() else {
            return Err(Invalid::Date);
        };
        if date != start.date {
            changes.info.push((
                "CreationDate",
                date.map(props::pdf_date).unwrap_or_default(),
            ));
        }
        after.date = date;
        for row in self.bookmarks.borrow().iter() {
            let text = tidy_line(&row.row.text());
            match &row.original {
                Some(b) if row.trash.is_active() => changes.deletes.push(b.path.clone()),
                Some(b) if text != b.title => {
                    if text.is_empty() {
                        return Err(Invalid::Other("A bookmark needs a title.".to_string()));
                    }
                    changes.renames.push((b.path.clone(), text));
                }
                Some(_) => {}
                None if !row.dropped.get() => changes.adds.push((text, row.page)),
                None => {}
            }
        }
        let password = self.password.borrow().clone();
        changes.password = password.clone();
        after.protected = match &password {
            PasswordChange::Keep => start.protected,
            PasswordChange::Set(_) => true,
            PasswordChange::Remove => false,
        };
        // The tag entry may hold a tag that Enter was not pressed for.
        let mut tags = self.tags.borrow().clone();
        props::add_tags(&mut tags, &self.tag_entry.text());
        Ok(Draft {
            changes,
            tags,
            cover: self.cover.borrow().clone(),
            title: (!title.is_empty()).then_some(title),
            password,
            collections: self
                .collections
                .iter()
                .map(|(name, check)| (name.clone(), check.is_active()))
                .collect(),
            after,
        })
    }

    // ---- Saving ----

    /// Save: the PDF is written on a background thread; the tags, cover and collections
    /// (kept in the settings) follow once that worked.
    fn save(&self) {
        if self.saving.get() {
            return;
        }
        let draft = match self.evaluate() {
            Ok(draft) => draft,
            Err(_) => return,
        };
        let path = self.start.path.clone();
        if (self.env.hooks.busy)(&path) {
            self.show_problem("This document is open in the reader. Save or close it there first.");
            return;
        }
        self.problem.set_visible(false);
        if draft.changes.is_empty() {
            self.finish_save(draft, Ok(()));
            return;
        }
        self.set_busy(true);
        let password = props::password_for(&self.env.passwords, &path);
        let changes = draft.changes.clone();
        let task = gio::spawn_blocking(move || props::save(&path, password.as_deref(), &changes));
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let result = task
                .await
                .unwrap_or_else(|_| Err("the engine stopped unexpectedly".to_string()));
            if let Some(form) = me.upgrade() {
                form.finish_save(draft, result);
            }
        });
    }

    /// The PDF was written (or not): the rest of the draft is applied and the editor is done,
    /// or it stays with a notice.
    fn finish_save(&self, draft: Draft, result: Result<(), String>) {
        let path = self.start.path.clone();
        if let Err(e) = result {
            self.set_busy(false);
            self.refresh();
            self.show_problem(&format!("Not saved: {e}"));
            return;
        }
        match &draft.password {
            PasswordChange::Keep => {}
            PasswordChange::Set(password) => {
                props::remember_password(&self.env.passwords, &path, password)
            }
            PasswordChange::Remove => props::forget_password(&self.env.passwords, &path),
        }
        let stored = {
            let mut settings = self.env.settings.borrow_mut();
            settings.set_tags(&path, &draft.tags);
            settings.set_cover(&path, draft.cover.clone());
            let now = [path.clone()];
            for (name, member) in &draft.collections {
                let was = self.start.collections.iter().any(|(n, m)| n == name && *m);
                if *member && !was {
                    settings.add_to_collection(name, &now);
                } else if !*member && was {
                    settings.remove_from_collection(name, &now);
                }
            }
            settings.save()
        };
        if let Err(e) = stored {
            (self.env.hooks.toast)(&format!("Could not save the library: {e}"));
        }
        (self.env.hooks.changed)(&path, draft.title.clone());
        self.saving.set(false);
        (self.done)(Done::Saved(Box::new(draft)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subject_keeps_its_lines_but_not_loose_ends() {
        assert_eq!(
            tidy_multiline("  Line one  \r\nLine two \n\n"),
            "Line one\nLine two"
        );
        assert_eq!(tidy_multiline("\n\n"), "");
        assert_eq!(tidy_line("  a \n b   c "), "a b c");
    }

    #[test]
    fn the_cover_is_described_in_words() {
        assert_eq!(cover_words(&CoverChoice::First), "First page");
        assert_eq!(cover_words(&CoverChoice::Page(6)), "Page 7");
        assert_eq!(
            cover_words(&CoverChoice::Image(PathBuf::from("/a/b/pic.png"))),
            "Picture: pic.png"
        );
    }

    #[test]
    fn bookmarks_are_counted_in_words() {
        assert_eq!(bookmark_count(0), "No bookmarks");
        assert_eq!(bookmark_count(1), "1 bookmark");
        assert_eq!(bookmark_count(12), "12 bookmarks");
    }

    #[test]
    fn the_first_page_as_cover_is_the_default_cover() {
        assert_eq!(cover_of_page(0), CoverChoice::First);
        assert_eq!(cover_of_page(4), CoverChoice::Page(4));
    }
}
