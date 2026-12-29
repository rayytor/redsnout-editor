//! Creating a new blank PDF document from scratch (`Ctrl+N`), ready to type into like a word
//! processor.

use adw::prelude::*;
use pdfcraft_engine::{DocId, FontFamily, Session};

/// Standard page size presets, in PDF points (1 pt = 1/72 inch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSizePreset {
    A4,
    Letter,
    Legal,
    A5,
    Custom,
}

impl PageSizePreset {
    pub const ALL: [Self; 5] = [Self::A4, Self::Letter, Self::Legal, Self::A5, Self::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Self::A4 => "A4 (210 × 297 mm)",
            Self::Letter => "US Letter (8.5 × 11 in)",
            Self::Legal => "US Legal (8.5 × 14 in)",
            Self::A5 => "A5 (148 × 210 mm)",
            Self::Custom => "Custom",
        }
    }

    /// Portrait `(width, height)` in points for built-in presets (`None` for `Custom`).
    pub fn portrait_pt(self) -> Option<(f64, f64)> {
        match self {
            Self::A4 => Some((595.28, 841.89)),
            Self::Letter => Some((612.0, 792.0)),
            Self::Legal => Some((612.0, 1008.0)),
            Self::A5 => Some((419.53, 595.28)),
            Self::Custom => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    Landscape,
}

impl Orientation {
    pub fn apply(self, width: f64, height: f64) -> (f64, f64) {
        let (short, long) = (width.min(height), width.max(height));
        match self {
            Self::Portrait => (short, long),
            Self::Landscape => (long, short),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Margins {
    Normal,
    Narrow,
    Wide,
}

impl Margins {
    pub const ALL: [Self; 3] = [Self::Normal, Self::Narrow, Self::Wide];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal (1 in / 25 mm)",
            Self::Narrow => "Narrow (0.5 in / 13 mm)",
            Self::Wide => "Wide (1.25 in / 32 mm)",
        }
    }

    pub fn points(self) -> f64 {
        match self {
            Self::Normal => 72.0,
            Self::Narrow => 36.0,
            Self::Wide => 90.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Millimeters,
    Inches,
}

impl Unit {
    pub fn to_points(self, value: f64) -> f64 {
        match self {
            Self::Millimeters => value * 72.0 / 25.4,
            Self::Inches => value * 72.0,
        }
    }
}

/// Complete specification for a newly created blank document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NewDocSpec {
    pub width_pt: f64,
    pub height_pt: f64,
    pub margin_pt: f64,
    pub family: FontFamily,
    pub font_size: f64,
}

impl Default for NewDocSpec {
    fn default() -> Self {
        Self::from_preset(
            PageSizePreset::A4,
            Orientation::Portrait,
            Margins::Normal,
            FontFamily::Helvetica,
            12.0,
        )
    }
}

impl NewDocSpec {
    pub fn from_preset(
        preset: PageSizePreset,
        orientation: Orientation,
        margins: Margins,
        family: FontFamily,
        font_size: f64,
    ) -> Self {
        let (w, h) = preset.portrait_pt().unwrap_or((595.28, 841.89));
        let (width_pt, height_pt) = orientation.apply(w, h);
        Self {
            width_pt,
            height_pt,
            margin_pt: margins.points(),
            family,
            font_size: font_size.clamp(6.0, 144.0),
        }
    }

    pub fn custom(
        width: f64,
        height: f64,
        unit: Unit,
        orientation: Orientation,
        margins: Margins,
        family: FontFamily,
        font_size: f64,
    ) -> Self {
        let w = unit.to_points(width).clamp(72.0, 14_400.0);
        let h = unit.to_points(height).clamp(72.0, 14_400.0);
        let (width_pt, height_pt) = orientation.apply(w, h);
        Self {
            width_pt,
            height_pt,
            margin_pt: margins.points(),
            family,
            font_size: font_size.clamp(6.0, 144.0),
        }
    }

    /// The writable area inside margins in view coordinates (points, y down): `[x0, y0, x1, y1]`.
    pub fn content_rect_view(&self) -> [f64; 4] {
        let margin = self
            .margin_pt
            .min((self.width_pt - 36.0).max(0.0) / 2.0)
            .min((self.height_pt - 36.0).max(0.0) / 2.0);
        [
            margin,
            margin,
            (self.width_pt - margin).max(margin + 36.0),
            (self.height_pt - margin).max(margin + 36.0),
        ]
    }

    /// Creates a new one-page blank PDF in a fresh engine session, ready for typing.
    pub fn create_session(&self) -> Result<(Session, DocId), String> {
        let mut session = Session::new();
        let blank = session
            .create_blank(self.width_pt, self.height_pt, 1)
            .map_err(|e| e.to_string())?;
        // The page keeps its margins, so that text goes on to a next page where they say. Put
        // in before the document is opened for the user: it is no step to undo.
        let id = session
            .open_new("Untitled.pdf", blank)
            .map_err(|e| e.to_string())?;
        let [left, top, right, bottom] = self.content_rect_view();
        let margins = [top, self.width_pt - right, self.height_pt - bottom, left];
        session
            .apply(
                id,
                pdfcraft_engine::Edit::SetPageMargins {
                    pages: vec![0],
                    margins,
                },
            )
            .map_err(|e| e.to_string())?;
        let bytes = session.save_bytes(id).map_err(|e| e.to_string())?;
        let mut session = Session::new();
        let id = session
            .open_new("Untitled.pdf", bytes)
            .map_err(|e| e.to_string())?;
        Ok((session, id))
    }
}

/// Opens the Libadwaita "New Document" dialog and calls `on_create` when the user confirms.
pub fn show_dialog(parent: &adw::ApplicationWindow, on_create: impl Fn(NewDocSpec) + 'static) {
    let size_model = gtk::StringList::new(&PageSizePreset::ALL.map(PageSizePreset::label));
    let size_row = adw::ComboRow::builder()
        .title("Page Size")
        .model(&size_model)
        .selected(0)
        .build();

    let custom_width = gtk::SpinButton::with_range(25.0, 2000.0, 1.0);
    custom_width.set_digits(1);
    custom_width.set_value(210.0);
    custom_width.set_valign(gtk::Align::Center);
    custom_width.set_tooltip_text(Some("Page width"));

    let custom_height = gtk::SpinButton::with_range(25.0, 2000.0, 1.0);
    custom_height.set_digits(1);
    custom_height.set_value(297.0);
    custom_height.set_valign(gtk::Align::Center);
    custom_height.set_tooltip_text(Some("Page height"));

    let unit_model = gtk::StringList::new(&["mm", "in"]);
    let unit_dropdown = gtk::DropDown::builder()
        .model(&unit_model)
        .selected(0)
        .valign(gtk::Align::Center)
        .build();

    let custom_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .valign(gtk::Align::Center)
        .build();
    custom_box.append(&custom_width);
    custom_box.append(&gtk::Label::new(Some("×")));
    custom_box.append(&custom_height);
    custom_box.append(&unit_dropdown);

    let custom_row = adw::ActionRow::builder()
        .title("Dimensions")
        .visible(false)
        .build();
    custom_row.add_suffix(&custom_box);

    let custom_row_vis = custom_row.clone();
    size_row.connect_selected_notify(move |row| {
        let is_custom = row.selected() == 4;
        custom_row_vis.set_visible(is_custom);
    });

    // Convert custom width/height smoothly when switching mm <-> in.
    let (cw_unit, ch_unit) = (custom_width.clone(), custom_height.clone());
    unit_dropdown.connect_selected_notify(move |dd| {
        if dd.selected() == 1 {
            // mm -> in
            cw_unit.set_range(1.0, 100.0);
            ch_unit.set_range(1.0, 100.0);
            cw_unit.set_increments(0.25, 1.0);
            ch_unit.set_increments(0.25, 1.0);
            cw_unit.set_digits(2);
            ch_unit.set_digits(2);
            cw_unit.set_value((cw_unit.value() / 25.4).clamp(1.0, 100.0));
            ch_unit.set_value((ch_unit.value() / 25.4).clamp(1.0, 100.0));
        } else {
            // in -> mm
            cw_unit.set_range(25.0, 2000.0);
            ch_unit.set_range(25.0, 2000.0);
            cw_unit.set_increments(1.0, 10.0);
            ch_unit.set_increments(1.0, 10.0);
            cw_unit.set_digits(1);
            ch_unit.set_digits(1);
            cw_unit.set_value((cw_unit.value() * 25.4).clamp(25.0, 2000.0));
            ch_unit.set_value((ch_unit.value() * 25.4).clamp(25.0, 2000.0));
        }
    });

    let orient_model = gtk::StringList::new(&["Portrait", "Landscape"]);
    let orient_row = adw::ComboRow::builder()
        .title("Orientation")
        .model(&orient_model)
        .selected(0)
        .build();

    let margin_model = gtk::StringList::new(&Margins::ALL.map(Margins::label));
    let margin_row = adw::ComboRow::builder()
        .title("Margins")
        .model(&margin_model)
        .selected(0)
        .build();

    let page_group = adw::PreferencesGroup::builder()
        .title("Page Layout")
        .build();
    page_group.add(&size_row);
    page_group.add(&custom_row);
    page_group.add(&orient_row);
    page_group.add(&margin_row);

    let font_model = gtk::StringList::new(&["Helvetica", "Times", "Courier"]);
    let font_row = adw::ComboRow::builder()
        .title("Font")
        .model(&font_model)
        .selected(0)
        .build();

    let size_adj = gtk::Adjustment::new(12.0, 6.0, 72.0, 1.0, 4.0, 0.0);
    let font_size_row = adw::SpinRow::builder()
        .title("Font Size")
        .subtitle("Points")
        .adjustment(&size_adj)
        .digits(1)
        .build();

    let text_group = adw::PreferencesGroup::builder()
        .title("Default Text Style")
        .build();
    text_group.add(&font_row);
    text_group.add(&font_size_row);

    let prefs = adw::PreferencesPage::new();
    prefs.add(&page_group);
    prefs.add(&text_group);

    let cancel = gtk::Button::with_label("Cancel");
    let create = gtk::Button::builder()
        .label("Create")
        .css_classes(["suggested-action"])
        .build();

    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&create);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&prefs));

    let dialog = adw::Dialog::builder()
        .title("New Document")
        .content_width(440)
        .child(&toolbar)
        .default_widget(&create)
        .focus_widget(&create)
        .build();

    let dlg_cancel = dialog.clone();
    cancel.connect_clicked(move |_| {
        dlg_cancel.close();
    });

    let dlg_create = dialog.clone();
    create.connect_clicked(move |_| {
        let preset = PageSizePreset::ALL
            .get(size_row.selected() as usize)
            .copied()
            .unwrap_or(PageSizePreset::A4);
        let orientation = if orient_row.selected() == 1 {
            Orientation::Landscape
        } else {
            Orientation::Portrait
        };
        let margins = Margins::ALL
            .get(margin_row.selected() as usize)
            .copied()
            .unwrap_or(Margins::Normal);
        let family = match font_row.selected() {
            1 => FontFamily::Times,
            2 => FontFamily::Courier,
            _ => FontFamily::Helvetica,
        };
        let font_size = font_size_row.value();
        let spec = if preset == PageSizePreset::Custom {
            let unit = if unit_dropdown.selected() == 1 {
                Unit::Inches
            } else {
                Unit::Millimeters
            };
            NewDocSpec::custom(
                custom_width.value(),
                custom_height.value(),
                unit,
                orientation,
                margins,
                family,
                font_size,
            )
        } else {
            NewDocSpec::from_preset(preset, orientation, margins, family, font_size)
        };
        dlg_create.close();
        on_create(spec);
    });

    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_engine::{BlockStyle, Edit, RangeStyle, TextAlign, TextScript};

    #[test]
    fn presets_orientations_and_margins_produce_expected_points() {
        let a4 = NewDocSpec::default();
        assert!((a4.width_pt - 595.28).abs() < 0.01);
        assert!((a4.height_pt - 841.89).abs() < 0.01);
        assert_eq!(a4.margin_pt, 72.0);
        assert_eq!(
            a4.content_rect_view(),
            [72.0, 72.0, 595.28 - 72.0, 841.89 - 72.0]
        );

        let land = NewDocSpec::from_preset(
            PageSizePreset::Letter,
            Orientation::Landscape,
            Margins::Narrow,
            FontFamily::Times,
            14.0,
        );
        assert_eq!((land.width_pt, land.height_pt), (792.0, 612.0));
        assert_eq!(land.margin_pt, 36.0);
        assert_eq!(land.family, FontFamily::Times);
        assert_eq!(land.font_size, 14.0);

        let custom = NewDocSpec::custom(
            8.5,
            11.0,
            Unit::Inches,
            Orientation::Portrait,
            Margins::Wide,
            FontFamily::Courier,
            10.0,
        );
        assert_eq!((custom.width_pt, custom.height_pt), (612.0, 792.0));
        assert_eq!(custom.margin_pt, 90.0);
    }

    #[test]
    fn blank_document_accepts_create_text_block_and_saves() {
        let spec = NewDocSpec::default();
        let (mut session, id) = spec.create_session().expect("create blank");
        let rect_view = spec.content_rect_view();
        let user_rect = [
            rect_view[0],
            spec.height_pt - rect_view[3],
            rect_view[2],
            spec.height_pt - rect_view[1],
        ];
        // Directly create a native rich TextBlock via Edit::CreateTextBlock.
        let style = BlockStyle {
            family: Some((spec.family, false, false)),
            size: Some(spec.font_size),
            width: Some(rect_view[2] - rect_view[0]),
            align: Some(TextAlign::Left),
            line_spacing: Some(1.5),
            ranges: vec![
                RangeStyle {
                    range: 0..5,
                    size: Some(18.0),
                    color: Some([0.8, 0.1, 0.1]),
                    underline: Some(true),
                    bold: Some(true),
                    ..Default::default()
                },
                RangeStyle {
                    range: 6..11,
                    strikethrough: Some(true),
                    script: Some(TextScript::Superscript),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        session
            .apply(
                id,
                Edit::CreateTextBlock {
                    page: 0,
                    rect: user_rect,
                    text: "Hello world\n• First item\n• Second item".into(),
                    style,
                },
            )
            .expect("create text block");

        let blocks = session.get(id).unwrap().text_blocks(0);
        // Each line the text was given is a paragraph of its own, as in a word processor.
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, ["Hello world", "• First item", "• Second item"]);

        let bytes = session.save_bytes(id).expect("save bytes");
        session.check_save(id, &bytes).expect("check save");
    }

    /// Alpha, Return, Beta, Return, Gamma on a blank page, as the window sends it: once a line end
    /// is typed after Beta, the draft goes on in Beta's own paragraph (block 1), not in block 0
    /// with the text of the lines before it, which the page has as paragraphs already.
    #[test]
    fn typing_three_lines_with_returns_on_a_blank_page() {
        let spec = NewDocSpec::default();
        let (mut session, id) = spec.create_session().expect("create blank");
        let rect_view = spec.content_rect_view();
        let rect = [
            rect_view[0],
            spec.height_pt - rect_view[3],
            rect_view[2],
            spec.height_pt - rect_view[1],
        ];
        let first = BlockStyle {
            family: Some((spec.family, false, false)),
            size: Some(spec.font_size),
            width: Some(rect_view[2] - rect_view[0]),
            push_below: true,
            list_item: true,
            ..Default::default()
        };
        session
            .apply(
                id,
                Edit::CreateTextBlock {
                    page: 0,
                    rect,
                    text: "Alpha".into(),
                    style: first,
                },
            )
            .expect("create");
        let typed = |rows_made| BlockStyle {
            width: Some(rect_view[2] - rect_view[0]),
            push_below: true,
            paragraphs: true,
            list_item: true,
            rows_made,
            ..Default::default()
        };
        let steps = [
            (0, "Alpha\n", 0),
            (0, "Alpha\nBeta", 1),
            (1, "Beta\n", 0),
            (1, "Beta\nGamma", 1),
        ];
        for (block, text, rows) in steps {
            session
                .apply(
                    id,
                    Edit::EditTextBlock {
                        page: 0,
                        block,
                        text: text.into(),
                        style: typed(rows),
                    },
                )
                .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        }
        let blocks = session.get(id).unwrap().text_blocks(0);
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, ["Alpha", "Beta", "Gamma"]);
    }

    /// A numbered list of three items, Return at the end of the second, a fourth item typed.
    #[test]
    fn a_new_list_item_in_the_middle_pushes_the_items_below_by_its_row() {
        let spec = NewDocSpec::default();
        let (mut session, id) = spec.create_session().expect("create blank");
        let rect_view = spec.content_rect_view();
        let rect = [
            rect_view[0],
            spec.height_pt - rect_view[3],
            rect_view[2],
            spec.height_pt - rect_view[1],
        ];
        let first = BlockStyle {
            family: Some((spec.family, false, false)),
            size: Some(spec.font_size),
            width: Some(rect_view[2] - rect_view[0]),
            push_below: true,
            list_item: true,
            ..Default::default()
        };
        session
            .apply(
                id,
                Edit::CreateTextBlock {
                    page: 0,
                    rect,
                    text: "1. One\n2. Two\n3. Three".into(),
                    style: first,
                },
            )
            .expect("create");
        let typed = |paragraphs| BlockStyle {
            push_below: true,
            paragraphs,
            list_item: true,
            ..Default::default()
        };
        for (block, text, paragraphs) in [
            (1, "2. Two\n3. ", true),
            (2, "3. M", false),
            (2, "3. Mid", false),
        ] {
            session
                .apply(
                    id,
                    Edit::EditTextBlock {
                        page: 0,
                        block,
                        text: text.into(),
                        style: typed(paragraphs),
                    },
                )
                .unwrap_or_else(|e| panic!("{text:?}: {e}"));
        }
        let blocks = session.get(id).unwrap().text_blocks(0);
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        // The window renumbers the items below (`renumber_below`); the engine keeps their text.
        assert_eq!(texts, ["1. One", "2. Two", "3. Mid", "3. Three"]);
        let tops: Vec<f64> = blocks.iter().map(|b| b.rect[3]).collect();
        assert!(tops.windows(2).all(|w| w[0] - w[1] > 10.0), "{tops:?}");
    }
}
