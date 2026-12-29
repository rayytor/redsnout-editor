//! The Organize Pages view: all pages of the document as a grid that fills the window, with a
//! row of page tools where the formatting icons are while reading. What the tools do is in
//! `thumbs.rs`, which the side panel shares.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::pagemap;
use crate::pages::PageView;
use crate::sidebar::action_button;
use crate::thumbs::Pages;

/// The pages (from 0) meant by what was typed, such as "2, 4, 6-8" or "10-" (to the end), in a
/// document of `count` pages. `None` if it is not page numbers, or names a page that is not
/// there.
fn typed_pages(text: &str, count: usize) -> Option<Vec<usize>> {
    let number = |text: &str| -> Option<usize> {
        let text = text.trim();
        let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let n = if digits { text.parse().ok()? } else { 0 };
        (1..=count).contains(&n).then_some(n)
    };
    let mut pages = Vec::new();
    for part in text.split([',', ';']).filter(|p| !p.trim().is_empty()) {
        let (first, last) = match part.split_once(['-', '–']) {
            None => (number(part)?, number(part)?),
            Some((first, last)) if last.trim().is_empty() => (number(first)?, count),
            Some((first, last)) => (number(first)?, number(last)?),
        };
        pages.extend(first.min(last) - 1..first.max(last));
    }
    pages.sort_unstable();
    pages.dedup();
    (!pages.is_empty()).then_some(pages)
}

/// What the row of tools says about the selection.
fn count_text(selected: usize, count: usize) -> String {
    match (selected, count) {
        (0, 1) => "1 page".to_owned(),
        (0, n) => format!("{n} pages"),
        (s, n) => format!("{s} of {n} selected"),
    }
}

pub struct Organize {
    view: std::rc::Weak<PageView>,
    pages: Rc<Pages>,
    /// The grid, with the enlarged page of the page the pointer rests on above it.
    overlay: gtk::Overlay,
    bar: adw::WrapBox,
    earlier: gtk::Button,
    later: gtk::Button,
    /// The tools that need a page to be selected.
    on_selected: Vec<gtk::Button>,
    /// The entries of the "more" menu that are not always possible.
    reverse: gio::SimpleAction,
    swap: gio::SimpleAction,
    replace: gio::SimpleAction,
    delete: gtk::Button,
    smaller: gtk::Button,
    larger: gtk::Button,
    count: gtk::Label,
}

impl Organize {
    pub fn new(view: &Rc<PageView>) -> Rc<Self> {
        let pages = Pages::grid(view);
        let overlay = gtk::Overlay::builder().child(pages.widget()).build();
        let peek = pages.enable_peek();
        overlay.add_overlay(&peek);
        // The enlarged page is kept inside the grid and never sizes it.
        overlay.set_clip_overlay(&peek, true);
        overlay.set_measure_overlay(&peek, false);

        let add = action_button("document-new-symbolic", "Add blank page");
        let insert = action_button("insert-object-symbolic", "Insert pages from another PDF");
        let duplicate = action_button("edit-copy-symbolic", "Duplicate");
        let left = action_button("object-rotate-left-symbolic", "Rotate left");
        let right = action_button("object-rotate-right-symbolic", "Rotate right");
        let earlier = action_button("go-previous-symbolic", "Move earlier");
        let later = action_button("go-next-symbolic", "Move later");
        let save = action_button(
            "document-save-as-symbolic",
            "Save selected pages as a new PDF",
        );
        let delete = action_button("user-trash-symbolic", "Delete");
        let smaller = action_button("zoom-out-symbolic", "Smaller pages");
        let larger = action_button("zoom-in-symbolic", "Larger pages");
        let count = gtk::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();

        let on = |button: &gtk::Button, run: fn(&Pages)| {
            let pages = pages.clone();
            button.connect_clicked(move |_| run(&pages));
        };
        on(&add, Pages::add_blank);
        on(&insert, Pages::insert_pdf);
        on(&duplicate, Pages::duplicate);
        on(&left, |p| p.rotate(-90));
        on(&right, |p| p.rotate(90));
        on(&earlier, |p| p.shift(true));
        on(&later, |p| p.shift(false));
        on(&save, Pages::split);
        on(&delete, Pages::delete);

        let bar = adw::WrapBox::builder()
            .child_spacing(4)
            .line_spacing(4)
            .css_classes(["toolbar"])
            .visible(false)
            .build();
        let line = || gtk::Separator::new(gtk::Orientation::Vertical);
        let [undo, redo] = crate::reader::undo_buttons();
        let select = select_button(view, &pages);
        let (more, [reverse, swap, replace]) = more_button(&pages);
        for widget in [
            undo.upcast_ref::<gtk::Widget>(),
            redo.upcast_ref(),
            line().upcast_ref(),
            add.upcast_ref(),
            insert.upcast_ref(),
            duplicate.upcast_ref(),
            line().upcast_ref(),
            left.upcast_ref(),
            right.upcast_ref(),
            earlier.upcast_ref(),
            later.upcast_ref(),
            line().upcast_ref(),
            save.upcast_ref(),
            delete.upcast_ref(),
            more.upcast_ref(),
            line().upcast_ref(),
            select.upcast_ref(),
            count.upcast_ref(),
            line().upcast_ref(),
            smaller.upcast_ref(),
            larger.upcast_ref(),
        ] {
            bar.append(widget);
        }

        let organize = Rc::new(Self {
            view: Rc::downgrade(view),
            pages,
            overlay,
            bar,
            earlier,
            later,
            on_selected: vec![duplicate, left, right, save],
            reverse,
            swap,
            replace,
            delete,
            smaller,
            larger,
            count,
        });
        organize.connect();
        organize.refresh();
        organize
    }

    fn connect(self: &Rc<Self>) {
        for (button, larger) in [(&self.smaller, false), (&self.larger, true)] {
            let me = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.zoom(larger);
                }
            });
        }
        let me = Rc::downgrade(self);
        self.pages.connect_selection_changed(move || {
            if let Some(me) = me.upgrade() {
                me.refresh();
            }
        });
        // A page that is opened is read: the view closes there.
        let (bar, view) = (self.bar.downgrade(), self.view.clone());
        self.pages.connect_open(move |page| {
            if let (Some(bar), Some(view)) = (bar.upgrade(), view.upgrade()) {
                let _ = bar.activate_action("win.organize", None);
                view.go_to_page(page);
            }
        });
        if let Some(view) = self.view.upgrade() {
            let pages = Rc::downgrade(&self.pages);
            view.connect_drive_organize(move |step| {
                if let Some(pages) = pages.upgrade() {
                    pages.drive(step);
                }
            });
            let me = Rc::downgrade(self);
            view.connect_pages_changed(move |map| {
                if let Some(me) = me.upgrade() {
                    me.pages.remap(map);
                    me.refresh();
                }
            });
        }
        // Ctrl and the mouse wheel change the size of the pages.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(self);
        wheel.connect_scroll(move |wheel, _, dy| {
            let ctrl = wheel
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK);
            match me.upgrade() {
                Some(me) if ctrl && dy != 0.0 => {
                    me.zoom(dy < 0.0);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.pages.widget().add_controller(wheel);
        // Escape closes the view.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(|keys, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(widget) = keys.widget()
            {
                let _ = widget.activate_action("win.organize", None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.pages.widget().add_controller(keys);
    }

    /// The grid of pages.
    pub fn widget(&self) -> &gtk::Overlay {
        &self.overlay
    }

    /// The row of tools. It is visible while the view is open.
    pub fn bar(&self) -> &adw::WrapBox {
        &self.bar
    }

    /// Another document was opened.
    pub fn load(&self, count: usize) {
        self.pages.load(count);
        self.refresh();
    }

    /// The view was opened: the page being read is selected, in view, and has the keyboard.
    pub fn start(&self) {
        if let Some(view) = self.view.upgrade() {
            self.pages.start_at(view.current_page());
        }
    }

    pub fn zoom(&self, larger: bool) {
        if self.pages.zoom(larger) {
            self.refresh();
        }
    }

    /// Greys out the tools that cannot apply to the pages selected, and counts those.
    fn refresh(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let count = view.page_count();
        let selected = self.pages.selected();
        for button in &self.on_selected {
            button.set_sensitive(!selected.is_empty());
        }
        self.earlier
            .set_sensitive(pagemap::can_shift(count, &selected, true));
        self.later
            .set_sensitive(pagemap::can_shift(count, &selected, false));
        self.reverse.set_enabled(count > 1);
        self.swap.set_enabled(selected.len() == 2);
        self.replace.set_enabled(!selected.is_empty());
        self.delete
            .set_sensitive(pagemap::can_delete(count, &selected));
        let (smaller, larger) = self.pages.can_zoom();
        self.smaller.set_sensitive(smaller);
        self.larger.set_sensitive(larger);
        self.count.set_label(&count_text(selected.len(), count));
    }
}

/// The button whose menu holds the less common page tools. Gives it, and the actions of
/// Reverse, Swap and Replace, which are greyed out when they cannot apply.
fn more_button(pages: &Rc<Pages>) -> (gtk::MenuButton, [gio::SimpleAction; 3]) {
    let actions = gio::SimpleActionGroup::new();
    let add = |name: &str, run: fn(&Pages)| {
        let action = gio::SimpleAction::new(name, None);
        let pages = pages.clone();
        action.connect_activate(move |_, _| run(&pages));
        actions.add_action(&action);
        action
    };
    let reverse = add("reverse", Pages::reverse);
    let swap = add("swap", Pages::swap);
    add("interleave", Pages::interleave);
    let replace = add("replace", Pages::replace);
    add("split", Pages::split_files);
    add("page-size", Pages::page_size);
    add("crop", Pages::crop);
    add("number", Pages::number);
    add("header-footer", Pages::header_footer);

    let menu = gio::Menu::new();
    for section in [
        &[
            ("Reverse Order", "more.reverse"),
            ("Swap Two Pages", "more.swap"),
        ][..],
        &[
            ("Interleave with a PDF…", "more.interleave"),
            ("Replace with a PDF…", "more.replace"),
        ],
        &[("Split into Files…", "more.split")],
        &[
            ("Page Size…", "more.page-size"),
            ("Crop Pages…", "more.crop"),
            ("Page Numbers…", "more.number"),
            ("Header and Footer…", "more.header-footer"),
        ],
    ] {
        let part = gio::Menu::new();
        for (label, action) in section {
            part.append(Some(label), Some(action));
        }
        menu.append_section(None, &part);
    }
    let button = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text("More page tools")
        .css_classes(["flat"])
        .menu_model(&menu)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("More page tools")]);
    button.insert_action_group("more", Some(&actions));
    (button, [reverse, swap, replace])
}

/// The button whose menu selects pages by their kind or by typed numbers.
fn select_button(view: &Rc<PageView>, pages: &Rc<Pages>) -> gtk::MenuButton {
    let actions = gio::SimpleActionGroup::new();
    let add = |name: &str, wanted: fn(&PageView) -> Vec<usize>| {
        let action = gio::SimpleAction::new(name, None);
        let (view, pages) = (Rc::downgrade(view), pages.clone());
        action.connect_activate(move |_, _| {
            if let Some(view) = view.upgrade() {
                let found = wanted(&view);
                if found.is_empty() {
                    view.notify("No such pages in this document");
                } else {
                    pages.select(&found);
                }
            }
        });
        actions.add_action(&action);
    };
    add("all", |v| (0..v.page_count()).collect());
    add("odd", |v| (0..v.page_count()).step_by(2).collect());
    add("even", |v| (1..v.page_count()).step_by(2).collect());
    add("portrait", |v| shaped(&v.page_sizes(), |w, h| w <= h));
    add("landscape", |v| shaped(&v.page_sizes(), |w, h| w > h));
    add("blank", PageView::blank_pages);

    let menu = gio::Menu::new();
    let typed = gio::MenuItem::new(None, None);
    typed.set_attribute_value("custom", Some(&"typed".to_variant()));
    let typing = gio::Menu::new();
    typing.append_item(&typed);
    menu.append_section(Some("Select Pages"), &typing);
    let kinds = gio::Menu::new();
    for (label, action) in [
        ("All", "organize.all"),
        ("Odd", "organize.odd"),
        ("Even", "organize.even"),
        ("Portrait", "organize.portrait"),
        ("Landscape", "organize.landscape"),
        ("Blank", "organize.blank"),
    ] {
        kinds.append(Some(label), Some(action));
    }
    menu.append_section(None, &kinds);

    let popover = gtk::PopoverMenu::from_model(Some(&menu));
    let entry = gtk::Entry::builder()
        .placeholder_text("2, 4, 6-8")
        .tooltip_text("Page numbers")
        .width_chars(14)
        .margin_start(6)
        .margin_end(6)
        .margin_bottom(6)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Page numbers to select")]);
    entry.connect_changed(|entry| entry.remove_css_class("error"));
    let (view, chosen, menu) = (Rc::downgrade(view), pages.clone(), popover.downgrade());
    entry.connect_activate(move |entry| {
        let count = view.upgrade().map_or(0, |v| v.page_count());
        match typed_pages(&entry.text(), count) {
            Some(pages) => {
                if let Some(menu) = menu.upgrade() {
                    menu.popdown();
                }
                chosen.select(&pages);
            }
            None => entry.add_css_class("error"),
        }
    });
    popover.add_child(&entry, "typed");
    // The pages get the keyboard back, for the Delete key and the arrows. The closing menu
    // gives it to its button first.
    let grid = Rc::downgrade(pages);
    popover.connect_closed(move |_| {
        let grid = grid.clone();
        glib::idle_add_local_once(move || {
            if let Some(pages) = grid.upgrade() {
                pages.focus();
            }
        });
    });

    let button = gtk::MenuButton::builder()
        .icon_name("edit-select-all-symbolic")
        .tooltip_text("Select pages")
        .css_classes(["flat"])
        .popover(&popover)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Select pages")]);
    button.insert_action_group("organize", Some(&actions));
    button
}

/// The pages whose width and height are as `wanted`.
fn shaped(sizes: &[(f64, f64)], wanted: fn(f64, f64) -> bool) -> Vec<usize> {
    let pages = sizes.iter().enumerate();
    pages
        .filter(|(_, (w, h))| wanted(*w, *h))
        .map(|(page, _)| page)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_page_numbers_and_ranges_are_understood() {
        assert_eq!(typed_pages("2, 4, 6-8", 10), Some(vec![1, 3, 5, 6, 7]));
        assert_eq!(typed_pages("8-6,7", 10), Some(vec![5, 6, 7]));
        assert_eq!(typed_pages(" 9 - ", 10), Some(vec![8, 9]));
        assert_eq!(typed_pages("3–4,", 10), Some(vec![2, 3]));
    }

    #[test]
    fn typed_text_that_names_no_page_is_refused() {
        for text in ["", " , ", "0", "11", "4-11", "two", "1-2-3", "-3", "+2"] {
            assert_eq!(typed_pages(text, 10), None, "{text:?}");
        }
    }

    #[test]
    fn the_count_tells_how_many_are_selected() {
        assert_eq!(count_text(0, 1), "1 page");
        assert_eq!(count_text(0, 14), "14 pages");
        assert_eq!(count_text(3, 14), "3 of 14 selected");
    }

    #[test]
    fn pages_are_found_by_their_shape() {
        let sizes = [(595.0, 842.0), (842.0, 595.0), (500.0, 500.0)];
        assert_eq!(shaped(&sizes, |w, h| w > h), [1]);
        assert_eq!(shaped(&sizes, |w, h| w <= h), [0, 2]);
    }
}
