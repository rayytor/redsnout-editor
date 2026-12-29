//! Page size, crop margins and page labels: the Organize Pages view's three dialogs, and the
//! reckoning behind them.

use adw::prelude::*;
use pdfcraft_engine::LabelStyle;

/// Points in a millimetre.
const POINTS_PER_MM: f64 = 72.0 / 25.4;

pub fn points(mm: f64) -> f64 {
    mm * POINTS_PER_MM
}

/// The sizes offered, as width and height in millimetres, standing upright.
const SIZES: [(&str, f64, f64); 5] = [
    ("A4", 210.0, 297.0),
    ("A5", 148.0, 210.0),
    ("A3", 297.0, 420.0),
    ("Letter", 215.9, 279.4),
    ("Legal", 215.9, 355.6),
];

/// The width and height in points of size `index` of the list, upright or on its side.
fn size_points(index: usize, landscape: bool) -> Option<(f64, f64)> {
    let &(_, width, height) = SIZES.get(index)?;
    let (width, height) = (points(width), points(height));
    Some(if landscape {
        (height, width)
    } else {
        (width, height)
    })
}

/// Margins as seen on a page (left, top, right, bottom) as the engine takes them (left,
/// bottom, right, top of the page as stored), for a page shown turned clockwise by
/// `rotation` degrees.
pub fn stored_margins(seen: [f64; 4], rotation: i64) -> [f64; 4] {
    let [left, top, right, bottom] = seen;
    match rotation.rem_euclid(360) {
        90 => [top, left, bottom, right],
        180 => [right, top, left, bottom],
        270 => [bottom, right, top, left],
        _ => [left, bottom, right, top],
    }
}

/// The unbroken runs of `pages` (sorted, without repeats), each as its first and last page.
pub fn runs(pages: &[usize]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == page => *last = page,
            _ => runs.push((page, page)),
        }
    }
    runs
}

/// The label style a drive script names: `1`, `i`, `I`, `a`, `A` or `none`.
pub fn style_named(name: &str) -> Option<LabelStyle> {
    STYLES.iter().find(|s| s.1 == name).map(|s| s.2)
}

/// What the style list says, the script's name for it, and the style.
const STYLES: [(&str, &str, LabelStyle); 6] = [
    ("1, 2, 3", "1", LabelStyle::Decimal),
    ("i, ii, iii", "i", LabelStyle::LowerRoman),
    ("I, II, III", "I", LabelStyle::UpperRoman),
    ("a, b, c", "a", LabelStyle::LowerAlpha),
    ("A, B, C", "A", LabelStyle::UpperAlpha),
    ("None", "none", LabelStyle::None),
];

fn boxed_list(rows: &[&gtk::Widget]) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for row in rows {
        list.append(*row);
    }
    list
}

fn dialog(heading: &str, body: &str, rows: &gtk::ListBox, apply: (&str, &str)) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.set_extra_child(Some(rows));
    dialog.add_responses(&[("cancel", "Cancel"), apply]);
    dialog.set_response_appearance(apply.0, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(apply.0));
    dialog.set_close_response("cancel");
    dialog
}

fn millimetres(title: &str, lowest: f64, value: f64) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(lowest, 5000.0, 1.0);
    row.set_title(title);
    row.set_digits(1);
    row.set_value(value);
    row
}

/// Asks for a page size; `done` gets the width and height in points as they are to be seen,
/// and whether the content is scaled to fit.
pub fn ask_size(
    parent: Option<&gtk::Window>,
    pages: usize,
    done: impl Fn((f64, f64), bool) + 'static,
) {
    let names: Vec<&str> = SIZES.iter().map(|s| s.0).chain(["Custom"]).collect();
    let size = adw::ComboRow::builder()
        .title("Size")
        .model(&gtk::StringList::new(&names))
        .build();
    let orientation = adw::ComboRow::builder()
        .title("Orientation")
        .model(&gtk::StringList::new(&["Portrait", "Landscape"]))
        .build();
    let width = millimetres("Width (mm)", 10.0, SIZES[0].1);
    let height = millimetres("Height (mm)", 10.0, SIZES[0].2);
    let scale = adw::SwitchRow::builder()
        .title("Scale the content to fit")
        .active(true)
        .build();
    // Width and height show the size chosen, and can be typed for a custom one.
    let show = {
        let (size, orientation) = (size.downgrade(), orientation.downgrade());
        let (width, height) = (width.downgrade(), height.downgrade());
        move || {
            let (Some(size), Some(orientation), Some(width), Some(height)) = (
                size.upgrade(),
                orientation.upgrade(),
                width.upgrade(),
                height.upgrade(),
            ) else {
                return;
            };
            let preset = SIZES.get(size.selected() as usize);
            if let Some(&(_, w, h)) = preset {
                let landscape = orientation.selected() == 1;
                width.set_value(if landscape { h } else { w });
                height.set_value(if landscape { w } else { h });
            }
            orientation.set_sensitive(preset.is_some());
            width.set_sensitive(preset.is_none());
            height.set_sensitive(preset.is_none());
        }
    };
    show();
    let again = show.clone();
    size.connect_selected_notify(move |_| again());
    orientation.connect_selected_notify(move |_| show());

    let rows = boxed_list(&[
        size.upcast_ref(),
        orientation.upcast_ref(),
        width.upcast_ref(),
        height.upcast_ref(),
        scale.upcast_ref(),
    ]);
    let which = if pages == 1 {
        "1 page gets".to_owned()
    } else {
        format!("{pages} pages get")
    };
    let body = format!("{which} the new size.");
    let dialog = dialog("Page Size", &body, &rows, ("apply", "Change Size"));
    dialog.connect_response(Some("apply"), move |_, _| {
        // Numbers still being typed count.
        width.update();
        height.update();
        let chosen = size_points(size.selected() as usize, orientation.selected() == 1)
            .unwrap_or_else(|| (points(width.value()), points(height.value())));
        done(chosen, scale.is_active());
    });
    dialog.present(parent);
}

/// Asks what to cut off the pages; `done` gets the margins in points as seen (left, top,
/// right, bottom), or `None` to take the crop away, which is offered if `cropped`.
pub fn ask_crop(
    parent: Option<&gtk::Window>,
    pages: usize,
    cropped: bool,
    done: impl Fn(Option<[f64; 4]>) + 'static,
) {
    let margins = ["Left (mm)", "Top (mm)", "Right (mm)", "Bottom (mm)"]
        .map(|title| millimetres(title, 0.0, 0.0));
    let rows: Vec<&gtk::Widget> = margins.iter().map(|m| m.upcast_ref()).collect();
    let rows = boxed_list(&rows);
    let which = if pages == 1 {
        "1 page".to_owned()
    } else {
        format!("{pages} pages")
    };
    let body = format!("What to cut off {which}, measured from the edges of the whole page.");
    let dialog = adw::AlertDialog::new(Some("Crop Pages"), Some(&body));
    dialog.set_extra_child(Some(&rows));
    dialog.add_responses(&[
        ("cancel", "Cancel"),
        ("remove", "Remove Crop"),
        ("crop", "Crop"),
    ]);
    dialog.set_response_appearance("crop", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("crop"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("remove", cropped);
    dialog.set_response_enabled("crop", false);
    for margin in &margins {
        let (dialog, all) = (
            dialog.downgrade(),
            margins.each_ref().map(|m| m.downgrade()),
        );
        margin.connect_value_notify(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                let cut = all.iter().filter_map(|m| m.upgrade());
                dialog.set_response_enabled("crop", cut.into_iter().any(|m| m.value() > 0.0));
            }
        });
    }
    dialog.connect_response(None, move |_, response| match response {
        "remove" => done(None),
        "crop" => done(Some(margins.each_ref().map(|m| {
            m.update();
            points(m.value())
        }))),
        _ => {}
    });
    dialog.present(parent);
}

/// Asks how the pages are numbered; `done` gets the style, the prefix and the first number.
pub fn ask_labels(
    parent: Option<&gtk::Window>,
    pages: usize,
    done: impl Fn(LabelStyle, &str, u32) + 'static,
) {
    let names: Vec<&str> = STYLES.iter().map(|s| s.0).collect();
    let style = adw::ComboRow::builder()
        .title("Style")
        .model(&gtk::StringList::new(&names))
        .build();
    let prefix = adw::EntryRow::builder()
        .title("Prefix (optional)")
        .activates_default(true)
        .build();
    let first = adw::SpinRow::with_range(1.0, 100_000.0, 1.0);
    first.set_title("First number");
    let rows = boxed_list(&[style.upcast_ref(), prefix.upcast_ref(), first.upcast_ref()]);
    let which = if pages == 1 {
        "1 page".to_owned()
    } else {
        format!("{pages} pages")
    };
    let body = format!(
        "How {which} are numbered in the page box and under the thumbnails. Nothing is \
         printed on the pages."
    );
    let dialog = dialog("Page Numbers", &body, &rows, ("apply", "Number Pages"));
    dialog.connect_response(Some("apply"), move |_, _| {
        first.update();
        if let Some(&(_, _, style)) = STYLES.get(style.selected() as usize) {
            done(style, &prefix.text(), first.value() as u32);
        }
    });
    dialog.present(parent);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01
    }

    #[test]
    fn millimetres_become_points() {
        assert!((points(25.4) - 72.0).abs() < 1e-9);
        assert!((points(210.0) - 595.2756).abs() < 0.001);
    }

    #[test]
    fn the_size_list_gives_upright_and_sideways_sizes() {
        assert!(close(size_points(0, false).unwrap(), (595.28, 841.89)));
        assert!(close(size_points(0, true).unwrap(), (841.89, 595.28)));
        assert!(close(size_points(1, false).unwrap(), (419.53, 595.28)));
        assert!(close(size_points(2, false).unwrap(), (841.89, 1190.55)));
        assert!(close(size_points(3, false).unwrap(), (612.0, 792.0)));
        assert!(close(size_points(4, false).unwrap(), (612.0, 1008.0)));
        // "Custom" is no size of the list.
        assert_eq!(size_points(5, false), None);
    }

    #[test]
    fn margins_follow_a_turned_page() {
        let seen = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(stored_margins(seen, 0), [1.0, 4.0, 3.0, 2.0]);
        assert_eq!(stored_margins(seen, 90), [2.0, 1.0, 4.0, 3.0]);
        assert_eq!(stored_margins(seen, 180), [3.0, 2.0, 1.0, 4.0]);
        assert_eq!(stored_margins(seen, 270), [4.0, 3.0, 2.0, 1.0]);
        assert_eq!(stored_margins(seen, -90), stored_margins(seen, 270));
    }

    #[test]
    fn selected_pages_fall_into_runs() {
        assert_eq!(runs(&[0, 1, 2, 5, 7, 8]), [(0, 2), (5, 5), (7, 8)]);
        assert!(runs(&[]).is_empty());
    }

    #[test]
    fn label_styles_are_named() {
        assert_eq!(style_named("i"), Some(LabelStyle::LowerRoman));
        assert_eq!(style_named("A"), Some(LabelStyle::UpperAlpha));
        assert_eq!(style_named("none"), Some(LabelStyle::None));
        assert_eq!(style_named("x"), None);
    }
}
