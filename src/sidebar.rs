//! The side panel: a switcher between the pages' thumbnails and the table of contents.
//!
//! The panel keeps no copy of the document: the thumbnails are in `thumbs.rs`, and the outline
//! is asked from the page view.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::pagemap;
use crate::pages::PageView;
use crate::search::OutlineEntry;
use crate::thumbs::Pages;

/// The room the contents rows keep to the left for each level of depth.
const INDENT: i32 = 14;

/// The index of the contents entry that holds `page`: the last one that starts on or before it.
/// `None` before the first entry.
fn entry_holding(pages: &[usize], page: usize) -> Option<usize> {
    pages.iter().rposition(|&p| p <= page)
}

/// The table-of-contents side of the panel.
struct Contents {
    view: std::rc::Weak<PageView>,
    stack: gtk::Stack,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    entries: RefCell<Vec<OutlineEntry>>,
}

impl Contents {
    fn new(view: &Rc<PageView>) -> Rc<Self> {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .activate_on_single_click(true)
            .css_classes(["navigation-sidebar"])
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("view-list-bullet-symbolic")
            .css_classes(["compact"])
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&scroller, Some("list"));
        stack.add_named(&empty, Some("empty"));
        stack.set_visible_child_name("empty");
        let contents = Rc::new(Self {
            view: Rc::downgrade(view),
            stack,
            list,
            scroller,
            entries: RefCell::new(Vec::new()),
        });
        // Shown when the Contents side comes up, once it has been laid out.
        let me = Rc::downgrade(&contents);
        contents.scroller.connect_map(move |_| {
            let me = me.clone();
            glib::idle_add_local_once(move || {
                if let Some(contents) = me.upgrade() {
                    contents.show_current();
                }
            });
        });
        let me = Rc::downgrade(&contents);
        contents.list.connect_row_activated(move |_, row| {
            let Some(contents) = me.upgrade() else { return };
            let page = usize::try_from(row.index())
                .ok()
                .and_then(|i| contents.entries.borrow().get(i).map(|e| e.page));
            if let (Some(page), Some(view)) = (page, contents.view.upgrade()) {
                view.go_to_page(page);
            }
        });
        contents
    }

    /// A new document: its outline, or the empty picture when it has none.
    fn load(&self) {
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        let entries = self.view.upgrade().map(|v| v.outline()).unwrap_or_default();
        for entry in &entries {
            let title = gtk::Label::builder()
                .label(&entry.title)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .margin_start(INDENT * entry.depth.min(8) as i32)
                .build();
            let page = gtk::Label::builder()
                .label((entry.page + 1).to_string())
                .xalign(1.0)
                .css_classes(["caption", "dim-label", "numeric"])
                .build();
            let row = gtk::Box::builder().spacing(8).build();
            row.append(&title);
            row.append(&page);
            self.list.append(&row);
        }
        self.stack
            .set_visible_child_name(if entries.is_empty() { "empty" } else { "list" });
        self.entries.replace(entries);
        self.show_current();
    }

    /// Marks the entry that holds the page being read and scrolls it into view.
    fn show_current(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let at = {
            let entries = self.entries.borrow();
            let pages: Vec<usize> = entries.iter().map(|e| e.page).collect();
            entry_holding(&pages, view.current_page())
        };
        let row = at.and_then(|i| self.list.row_at_index(i as i32));
        match &row {
            Some(row) => self.list.select_row(Some(row)),
            None => self.list.unselect_all(),
        }
        if let Some(row) = row
            && self.list.is_mapped()
            && let Some(bounds) = row.compute_bounds(&self.list)
        {
            let adjustment = self.scroller.vadjustment();
            let (top, bottom) = (
                f64::from(bounds.y()),
                f64::from(bounds.y() + bounds.height()),
            );
            if top < adjustment.value() {
                adjustment.set_value(top);
            } else if bottom > adjustment.value() + adjustment.page_size() {
                adjustment.set_value(bottom - adjustment.page_size());
            }
        }
    }
}

/// The buttons under the thumbnails.
struct Actions {
    bar: gtk::ActionBar,
    add: gtk::Button,
    insert: gtk::Button,
    up: gtk::Button,
    down: gtk::Button,
    delete: gtk::Button,
    split: gtk::Button,
}

/// A button with only an icon, a hover label and a screen-reader name. It never takes the
/// keyboard from the thumbnails (so the Delete key keeps working).
pub fn action_button(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .focus_on_click(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

impl Actions {
    fn new() -> Self {
        let bar = gtk::ActionBar::new();
        let add = action_button("document-new-symbolic", "Add blank page");
        let insert = action_button("insert-object-symbolic", "Insert pages from another PDF");
        let up = action_button("go-up-symbolic", "Move up");
        let down = action_button("go-down-symbolic", "Move down");
        let delete = action_button("user-trash-symbolic", "Delete");
        let split = action_button(
            "document-save-as-symbolic",
            "Save selected pages as a new PDF",
        );
        bar.pack_start(&add);
        bar.pack_start(&insert);
        bar.pack_start(&up);
        bar.pack_start(&down);
        bar.pack_end(&split);
        bar.pack_end(&delete);
        Self {
            bar,
            add,
            insert,
            up,
            down,
            delete,
            split,
        }
    }
}

/// The side panel.
pub struct Sidebar {
    root: gtk::Box,
    view: std::rc::Weak<PageView>,
    pages: Rc<Pages>,
    contents: Rc<Contents>,
    /// The buttons under the thumbnails.
    actions: Actions,
}

impl Sidebar {
    pub fn new(view: &Rc<PageView>) -> Rc<Self> {
        let pages = Pages::column(view);
        let contents = Contents::new(view);

        let stack = gtk::Stack::builder().vexpand(true).build();
        stack.add_named(pages.widget(), Some("pages"));
        stack.add_named(&contents.stack, Some("contents"));

        // Pages or Contents: a stock toggle group with icons only.
        let switcher = adw::ToggleGroup::builder()
            .homogeneous(true)
            .halign(gtk::Align::Fill)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        switcher.add(switch_toggle("pages", "view-grid-symbolic", "Pages"));
        switcher.add(switch_toggle(
            "contents",
            "view-list-bullet-symbolic",
            "Contents",
        ));
        switcher.set_active_name(Some("pages"));

        let actions = Actions::new();
        {
            let stack = stack.clone();
            let bar = actions.bar.clone();
            switcher.connect_active_name_notify(move |group| {
                if let Some(name) = group.active_name() {
                    stack.set_visible_child_name(&name);
                    // The page buttons belong to the thumbnails.
                    bar.set_visible(name == "pages");
                }
            });
        }

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        root.append(&switcher);
        root.append(&stack);
        root.append(&actions.bar);

        let sidebar = Rc::new(Self {
            root,
            view: Rc::downgrade(view),
            pages,
            contents,
            actions,
        });
        let me = Rc::downgrade(&sidebar);
        sidebar.pages.connect_selection_changed(move || {
            if let Some(sidebar) = me.upgrade() {
                sidebar.update_actions();
            }
        });
        sidebar.connect_actions();
        sidebar.update_actions();
        // Which page is current follows the page view, and is shown when the panel appears.
        let me = Rc::downgrade(&sidebar);
        view.connect_view_change(move || {
            if let Some(sidebar) = me.upgrade() {
                sidebar.show_current();
                sidebar.update_actions();
            }
        });
        // Pages were deleted, moved or added (or that was undone or redone): the list, the
        // pictures and the contents follow.
        let me = Rc::downgrade(&sidebar);
        view.connect_pages_changed(move |map| {
            if let Some(sidebar) = me.upgrade() {
                sidebar.pages.remap(map);
                sidebar.contents.load();
                sidebar.update_actions();
            }
        });
        let me = Rc::downgrade(&sidebar);
        sidebar.root.connect_map(move |_| {
            if let Some(sidebar) = me.upgrade() {
                // After the panel has been laid out.
                glib::idle_add_local_once(move || {
                    sidebar.show_current();
                    sidebar.pages.queue_update();
                });
            }
        });
        sidebar
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// A document was opened: new thumbnails and a new outline.
    pub fn document_opened(&self, view: &PageView) {
        self.pages.load(view.page_count());
        self.contents.load();
        self.update_actions();
    }

    fn show_current(&self) {
        self.pages.show_current();
        self.contents.show_current();
    }

    /// Greys out the buttons that cannot apply to the pages selected.
    fn update_actions(&self) {
        let Some(view) = self.view.upgrade() else {
            return;
        };
        let count = view.page_count();
        let selected = self.pages.selected();
        let a = &self.actions;
        a.add.set_sensitive(count > 0);
        a.insert.set_sensitive(count > 0);
        a.up.set_sensitive(pagemap::can_shift(count, &selected, true));
        a.down
            .set_sensitive(pagemap::can_shift(count, &selected, false));
        a.delete
            .set_sensitive(pagemap::can_delete(count, &selected));
        a.split.set_sensitive(count > 0 && !selected.is_empty());
    }

    fn connect_actions(&self) {
        let a = &self.actions;
        let on = |button: &gtk::Button, run: fn(&Pages)| {
            let me = Rc::downgrade(&self.pages);
            button.connect_clicked(move |_| {
                if let Some(pages) = me.upgrade() {
                    run(&pages);
                }
            });
        };
        on(&a.add, Pages::add_blank);
        on(&a.insert, Pages::insert_pdf);
        on(&a.up, |s| s.shift(true));
        on(&a.down, |s| s.shift(false));
        on(&a.delete, Pages::delete);
        on(&a.split, Pages::split);
    }
}

/// One of the two switcher choices.
fn switch_toggle(name: &str, icon: &str, label: &str) -> adw::Toggle {
    adw::Toggle::builder()
        .name(name)
        .icon_name(icon)
        .tooltip(label)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_holding_a_page_is_the_last_one_that_starts_before_it() {
        let pages = [0, 2, 2, 5, 9];
        assert_eq!(entry_holding(&pages, 0), Some(0));
        assert_eq!(entry_holding(&pages, 1), Some(0));
        assert_eq!(entry_holding(&pages, 2), Some(2));
        assert_eq!(entry_holding(&pages, 4), Some(2));
        assert_eq!(entry_holding(&pages, 5), Some(3));
        assert_eq!(entry_holding(&pages, 100), Some(4));
        assert_eq!(entry_holding(&[3, 4], 1), None);
        assert_eq!(entry_holding(&[], 1), None);
    }
}
