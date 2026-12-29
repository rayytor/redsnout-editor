//! The shelf at the top of the library: the document read last as a large card (cover, name,
//! the page it was left on, how far that is and a Continue button), and next to it, under a
//! "Recently Read" heading, up to four read before it as small cards (cover, name, page).
//! Clicking a cover or Continue opens that document where it was left.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;

use crate::cover;

/// The most documents on the shelf: the large card and four small ones.
pub const SHELF_SIZE: usize = 5;

const HERO_COVER: (i32, i32) = (150, 212);
const RECENT_COVER: (i32, i32) = (96, 136);

/// A document on the shelf.
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    /// The page it was left on, counted from 1.
    pub page: usize,
    /// How many pages it has; 0 when not known.
    pub pages: usize,
    /// Its cover, once drawn.
    pub cover: Option<gdk::Paintable>,
}

/// "Page 5 of 162", or "Page 5" when the page count is not known.
pub fn page_text(page: usize, pages: usize) -> String {
    if pages > 0 {
        format!("Page {page} of {pages}")
    } else {
        format!("Page {page}")
    }
}

/// Fills `shelf` with cards for `entries` (the most recent first); `on_open` is called with
/// the document to read when a card is clicked. No entries leaves it empty. `narrow` is for a
/// phone-sized window: the large card's text and Continue button may then be as narrow as the
/// room needs.
pub fn fill(shelf: &adw::WrapBox, entries: &[Entry], on_open: &Rc<dyn Fn(&Path)>, narrow: bool) {
    shelf.remove_all();
    let Some((hero, earlier)) = entries.split_first() else {
        return;
    };
    let mut parts = vec![hero_card(hero, on_open, narrow)];
    if !earlier.is_empty() {
        parts.push(recent_group(
            &earlier[..earlier.len().min(SHELF_SIZE - 1)],
            on_open,
        ));
    }
    // The shelf wraps like words: the recent group moves under the large card when the
    // window is too narrow for both.
    for part in parts {
        part.set_halign(gtk::Align::Start);
        shelf.append(&part);
    }
}

fn opener(path: &Path, on_open: &Rc<dyn Fn(&Path)>) -> impl Fn(&gtk::Button) + 'static {
    let (path, on_open) = (path.to_path_buf(), on_open.clone());
    move |_| on_open(&path)
}

/// A cover that opens the document when clicked. The button is the stock card (no padding,
/// its own border and hover look), exactly as big as the cover.
fn cover_button(entry: &Entry, room: (i32, i32), on_open: &Rc<dyn Fn(&Path)>) -> gtk::Button {
    let view = cover::View::new(room, "x-office-document-symbolic");
    view.frame.remove_css_class("card");
    view.set(entry.cover.as_ref());
    let button = gtk::Button::builder()
        .child(&view.frame)
        .tooltip_text(entry.path.display().to_string())
        .css_classes(["card"])
        .overflow(gtk::Overflow::Hidden)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&entry.name)]);
    button.connect_clicked(opener(&entry.path, on_open));
    button
}

/// The most letters a title can have that never needs more than two rows on the shelf.
const SHORT_TITLE: usize = 8;

fn hero_card(entry: &Entry, on_open: &Rc<dyn Fn(&Path)>, narrow: bool) -> gtk::Widget {
    let title = gtk::Label::builder()
        .label(&entry.name)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(16)
        .css_classes(["title-2"])
        .build();
    // A long title is cut after two rows. A short one is never cut: GTK takes a cut label to
    // be at least as wide as its "…", which is wider than a name like "02", and warned
    // ("natural size must be >= min size") at every refresh of the library.
    if entry.name.chars().count() > SHORT_TITLE {
        title.set_lines(2);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    }
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .valign(gtk::Align::Center)
        .width_request(if narrow { 0 } else { 220 })
        .build();
    text.append(&title);
    let where_ = gtk::Label::builder()
        .label(page_text(entry.page, entry.pages))
        .xalign(0.0)
        .css_classes(["dim-label", "numeric"])
        .build();
    text.append(&where_);
    // The button is also the progress bar: its background fills up as far as the reader
    // has got.
    let fraction = if entry.pages > 0 {
        (entry.page as f64 / entry.pages as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill = gtk::ProgressBar::builder()
        .fraction(fraction)
        .valign(gtk::Align::Fill)
        .can_target(false)
        .build();
    let label = gtk::Label::builder()
        .label("Continue")
        .css_classes(["heading"])
        .build();
    let inside = gtk::Overlay::builder().child(&fill).build();
    inside.add_overlay(&label);
    let resume = gtk::Button::builder()
        .child(&inside)
        .halign(if narrow {
            gtk::Align::Fill
        } else {
            gtk::Align::Start
        })
        .width_request(if narrow { 0 } else { 180 })
        .margin_top(8)
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["pill", "continue"])
        .build();
    resume.update_property(&[gtk::accessible::Property::Label("Continue")]);
    resume.connect_clicked(opener(&entry.path, on_open));
    text.append(&resume);

    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(18)
        .valign(gtk::Align::Start)
        .css_classes(["card"])
        .build();
    let cover = cover_button(entry, HERO_COVER, on_open);
    cover.set_margin_top(12);
    cover.set_margin_bottom(12);
    cover.set_margin_start(12);
    text.set_margin_end(if narrow { 12 } else { 24 });
    row.append(&cover);
    row.append(&text);
    row.upcast()
}

fn recent_group(entries: &[Entry], on_open: &Rc<dyn Fn(&Path)>) -> gtk::Widget {
    let heading = gtk::Label::builder()
        .label("Recently Read")
        .xalign(0.0)
        .css_classes(["heading", "dim-label"])
        .build();
    let row = adw::WrapBox::builder()
        .child_spacing(12)
        .line_spacing(12)
        .build();
    for entry in entries {
        row.append(&recent_card(entry, on_open));
    }
    let group = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .valign(gtk::Align::Start)
        .build();
    group.append(&heading);
    group.append(&row);
    group.upcast()
}

fn recent_card(entry: &Entry, on_open: &Rc<dyn Fn(&Path)>) -> gtk::Button {
    let view = cover::View::new(RECENT_COVER, "x-office-document-symbolic");
    view.frame.remove_css_class("card");
    view.set(entry.cover.as_ref());
    let name = gtk::Label::builder()
        .label(&entry.name)
        .xalign(0.0)
        .max_width_chars(1)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption-heading"])
        .build();
    let where_ = gtk::Label::builder()
        .label(page_text(entry.page, entry.pages))
        .xalign(0.0)
        .max_width_chars(1)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label", "numeric"])
        .build();
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .width_request(RECENT_COVER.0)
        .build();
    for label in [&name, &where_] {
        label.set_margin_start(6);
        label.set_margin_end(6);
    }
    name.set_margin_top(6);
    where_.set_margin_bottom(6);
    body.append(&view.frame);
    body.append(&name);
    body.append(&where_);
    let button = gtk::Button::builder()
        .child(&body)
        .valign(gtk::Align::Start)
        .tooltip_text(entry.path.display().to_string())
        .css_classes(["card"])
        .overflow(gtk::Overflow::Hidden)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&entry.name)]);
    button.connect_clicked(opener(&entry.path, on_open));
    button
}

#[cfg(test)]
mod tests {
    use super::page_text;

    #[test]
    fn the_page_reads_as_words() {
        assert_eq!(page_text(5, 162), "Page 5 of 162");
        assert_eq!(page_text(3, 0), "Page 3");
    }
}
