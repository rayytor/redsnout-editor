//! Headers and footers: what goes on the pages, and the dialog that asks for it.

use adw::prelude::*;
use gtk::{gio, glib};
use pdfcraft_engine::HeaderFooter;

use crate::pagesetup::points;

/// The engine's sign for the page's number, and for how many pages there are.
const PAGE_NUMBER: &str = "<<1>>";
const PAGE_COUNT: &str = "<<n>>";

/// The places for text, in the engine's order, as a drive script names them.
const PLACES: [&str; 6] = ["hl", "hc", "hr", "fl", "fc", "fr"];

/// A header and footer as asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadFoot {
    /// Left, centre and right of the header, then of the footer.
    pub text: [String; 6],
    /// Font size in points.
    pub size: f64,
    /// Distance from the page's edges in millimetres.
    pub margin: f64,
    /// The document's first page gets none.
    pub skip_first: bool,
}

impl Default for HeadFoot {
    fn default() -> Self {
        Self {
            text: Default::default(),
            size: 10.0,
            margin: 10.0,
            skip_first: false,
        }
    }
}

impl HeadFoot {
    /// As the engine takes it. A page shows its own number in the document, whichever pages
    /// were chosen.
    pub fn settings(&self) -> HeaderFooter {
        HeaderFooter {
            text: self.text.clone(),
            font_size: self.size,
            margins: [points(self.margin); 4],
            number_by_place: true,
            ..HeaderFooter::default()
        }
    }

    /// Reads a drive script's words: parts divided by `|`, each `hl TEXT` (header left, and so
    /// on for the other places), `size PT`, `margin MM` or `skipfirst`.
    pub fn from_script(words: &str) -> Self {
        let mut asked = Self::default();
        for part in words.split('|') {
            let part = part.trim();
            let (word, rest) = part.split_once(' ').unwrap_or((part, ""));
            match word {
                "size" => asked.size = rest.parse().unwrap_or(asked.size),
                "margin" => asked.margin = rest.parse().unwrap_or(asked.margin),
                "skipfirst" => asked.skip_first = true,
                _ => {
                    let place = PLACES.iter().position(|p| *p == word);
                    if let Some(text) = place.and_then(|i| asked.text.get_mut(i)) {
                        *text = rest.to_owned();
                    }
                }
            }
        }
        asked
    }
}

/// What the dialog was closed with.
pub enum Answer {
    Add(HeadFoot),
    Remove,
}

/// A row for one text, with a menu that inserts the signs for page numbers.
fn text_row(title: &str) -> adw::EntryRow {
    let row = adw::EntryRow::builder().title(title).build();
    let menu = gio::Menu::new();
    let actions = gio::SimpleActionGroup::new();
    for (label, name, sign) in [
        ("Page Number", "page", PAGE_NUMBER),
        ("Number of Pages", "count", PAGE_COUNT),
    ] {
        menu.append(Some(label), Some(&format!("insert.{name}")));
        let action = gio::SimpleAction::new(name, None);
        let row = row.downgrade();
        action.connect_activate(move |_, _| {
            if let Some(row) = row.upgrade() {
                row.delete_selection();
                let mut at = row.position();
                row.insert_text(sign, &mut at);
                row.set_position(at);
            }
        });
        actions.add_action(&action);
    }
    let insert = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Insert Page Number")
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .menu_model(&menu)
        .build();
    insert.update_property(&[gtk::accessible::Property::Label("Insert page number")]);
    insert.insert_action_group("insert", Some(&actions));
    // Typing goes on in the row, after the sign.
    if let Some(popover) = insert.popover() {
        let row = row.downgrade();
        popover.connect_closed(move |_| {
            let row = row.clone();
            glib::idle_add_local_once(move || {
                if let Some(row) = row.upgrade() {
                    let at = row.position();
                    row.grab_focus();
                    row.select_region(at, at);
                }
            });
        });
    }
    row.add_suffix(&insert);
    row
}

/// Asks for a header and footer. `selected` is how many pages are selected, `removable` whether
/// the document has a header or footer Redsnout Editor can take away. `done` gets the answer and
/// whether it is for the selected pages only.
pub fn ask(
    parent: Option<&gtk::Window>,
    selected: usize,
    removable: bool,
    done: impl Fn(Answer, bool) + 'static,
) {
    let start = HeadFoot::default();
    let rows: Vec<adw::EntryRow> = ["Left", "Center", "Right"]
        .repeat(2)
        .into_iter()
        .map(text_row)
        .collect();
    let header = adw::PreferencesGroup::builder()
        .title("Header")
        .description(glib::markup_escape_text(&format!(
            "{PAGE_NUMBER} stands for the page number, {PAGE_COUNT} for the number of pages."
        )))
        .build();
    let footer = adw::PreferencesGroup::builder().title("Footer").build();
    for (i, row) in rows.iter().enumerate() {
        if i < 3 { &header } else { &footer }.add(row);
    }

    let size = adw::SpinRow::with_range(4.0, 72.0, 1.0);
    size.set_title("Font size");
    size.set_value(start.size);
    let margin = adw::SpinRow::with_range(0.0, 100.0, 1.0);
    margin.set_title("Distance from the edge (mm)");
    margin.set_value(start.margin);
    let mut ranges = vec!["All pages".to_owned()];
    match selected {
        0 => {}
        1 => ranges.push("Selected page".to_owned()),
        n => ranges.push(format!("{n} selected pages")),
    }
    let ranges: Vec<&str> = ranges.iter().map(String::as_str).collect();
    let range = adw::ComboRow::builder()
        .title("Pages")
        .model(&gtk::StringList::new(&ranges))
        .build();
    let skip = adw::SwitchRow::builder()
        .title("Skip the first page")
        .build();
    let options = adw::PreferencesGroup::new();
    for row in [
        size.upcast_ref::<gtk::Widget>(),
        margin.upcast_ref(),
        range.upcast_ref(),
        skip.upcast_ref(),
    ] {
        options.add(row);
    }
    let remove = adw::ButtonRow::builder()
        .title("Remove Header and Footer")
        .sensitive(removable)
        .build();
    remove.add_css_class("destructive-action");
    let removing = adw::PreferencesGroup::new();
    removing.add(&remove);

    let page = adw::PreferencesPage::new();
    for group in [&header, &footer, &options, &removing] {
        page.add(group);
    }
    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::builder()
        .label("Apply")
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let bar = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    bar.pack_start(&cancel);
    bar.pack_end(&apply);
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&bar);
    let dialog = adw::Dialog::builder()
        .title("Header and Footer")
        .content_width(480)
        .content_height(640)
        .child(&view)
        .default_widget(&apply)
        .focus_widget(&rows[0])
        .build();

    for row in &rows {
        row.set_activates_default(true);
        let apply = apply.downgrade();
        let all: Vec<_> = rows.iter().map(|r| r.downgrade()).collect();
        row.connect_changed(move |_| {
            let typed = all
                .iter()
                .filter_map(|r| r.upgrade())
                .any(|r| !r.text().trim().is_empty());
            if let Some(apply) = apply.upgrade() {
                apply.set_sensitive(typed);
            }
        });
    }
    let close = dialog.downgrade();
    let close = move || {
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
    };
    let closing = close.clone();
    cancel.connect_clicked(move |_| closing());
    let done = std::rc::Rc::new(done);
    let (told, closing, chosen) = (done.clone(), close.clone(), range.downgrade());
    remove.connect_activated(move |_| {
        let only_selected = chosen.upgrade().is_some_and(|r| r.selected() == 1);
        closing();
        told(Answer::Remove, only_selected);
    });
    apply.connect_clicked(move |_| {
        // Numbers still being typed count.
        size.update();
        margin.update();
        let mut asked = HeadFoot {
            size: size.value(),
            margin: margin.value(),
            skip_first: skip.is_active(),
            ..HeadFoot::default()
        };
        for (text, row) in asked.text.iter_mut().zip(&rows) {
            *text = row.text().trim().to_owned();
        }
        let only_selected = range.selected() == 1;
        close();
        done(Answer::Add(asked), only_selected);
    });
    dialog.present(parent);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_says_each_place_and_the_looks() {
        let asked = HeadFoot::from_script(
            "hl Öğrenci çalışma | fc Sayfa <<1>> / <<n>> | size 9 | margin 7.5 | skipfirst",
        );
        assert_eq!(asked.text[0], "Öğrenci çalışma");
        assert_eq!(asked.text[4], "Sayfa <<1>> / <<n>>");
        assert_eq!((asked.size, asked.margin), (9.0, 7.5));
        assert!(asked.skip_first);
        assert_eq!(asked.text.iter().filter(|t| !t.is_empty()).count(), 2);
        assert_eq!(HeadFoot::from_script(""), HeadFoot::default());
    }

    #[test]
    fn the_engine_gets_points_and_numbers_pages_by_their_place() {
        let settings = HeadFoot {
            margin: 25.4,
            ..HeadFoot::default()
        }
        .settings();
        assert!(settings.margins.iter().all(|m| (m - 72.0).abs() < 1e-9));
        assert!(settings.number_by_place);
        assert_eq!(settings.start_number, 1);
    }
}
