//! The buttons, menus and dialogs of the object tool: what can be done with the paragraphs,
//! pictures and shapes selected on the page. Every command is an action named `obj.…`, so the
//! toolbar's popovers and the right-click menu share them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use pdfcraft_engine::ArrangeOrder;

use crate::canvas::{
    self, AlignKind, CenterPageKind, DistributeKind, GridConfig, MatchSizeKind, ObjectFilter,
    RulerUnit,
};
use crate::pages::{ObjectInfo, PageView};
use crate::reader::icon_button;
use crate::settings::Settings;

/// What has to be selected for a command to make sense.
#[derive(Clone, Copy)]
enum Needs {
    Any,
    One,
    Two,
    Three,
    Text,
    Texts,
    Picture,
    Crop,
    Copied,
}

impl Needs {
    fn met(self, info: &ObjectInfo, copied: bool) -> bool {
        match self {
            Self::Any => info.count > 0,
            Self::One => info.count == 1,
            Self::Two => info.count >= 2,
            Self::Three => info.count >= 3,
            Self::Text => info.count == 1 && info.paragraphs == 1,
            Self::Texts => info.paragraphs >= 2 && info.paragraphs == info.count,
            Self::Picture => info.count == 1 && info.pictures == 1,
            Self::Crop => info.cropping,
            Self::Copied => copied,
        }
    }
}

type Run = fn(&Commands);

/// Every command: its action's name, what it needs, and what it does.
const COMMANDS: [(&str, Needs, Run); 42] = [
    ("align-left", Needs::Any, |c| {
        c.view.align_objects(AlignKind::Left)
    }),
    ("align-center", Needs::Any, |c| {
        c.view.align_objects(AlignKind::CenterH)
    }),
    ("align-right", Needs::Any, |c| {
        c.view.align_objects(AlignKind::Right)
    }),
    ("align-top", Needs::Any, |c| {
        c.view.align_objects(AlignKind::Top)
    }),
    ("align-middle", Needs::Any, |c| {
        c.view.align_objects(AlignKind::CenterV)
    }),
    ("align-bottom", Needs::Any, |c| {
        c.view.align_objects(AlignKind::Bottom)
    }),
    ("center-across", Needs::Any, |c| {
        c.view.center_objects(CenterPageKind::Horizontal)
    }),
    ("center-down", Needs::Any, |c| {
        c.view.center_objects(CenterPageKind::Vertical)
    }),
    ("center-both", Needs::Any, |c| {
        c.view.center_objects(CenterPageKind::Both)
    }),
    ("distribute-across", Needs::Three, |c| {
        c.view.distribute_objects(DistributeKind::Horizontal)
    }),
    ("distribute-down", Needs::Three, |c| {
        c.view.distribute_objects(DistributeKind::Vertical)
    }),
    ("same-width", Needs::Two, |c| {
        c.view.match_objects(MatchSizeKind::Width)
    }),
    ("same-height", Needs::Two, |c| {
        c.view.match_objects(MatchSizeKind::Height)
    }),
    ("same-size", Needs::Two, |c| {
        c.view.match_objects(MatchSizeKind::Both)
    }),
    ("to-front", Needs::One, |c| {
        c.view.arrange_object(ArrangeOrder::BringToFront)
    }),
    ("forward", Needs::One, |c| {
        c.view.arrange_object(ArrangeOrder::BringForward)
    }),
    ("backward", Needs::One, |c| {
        c.view.arrange_object(ArrangeOrder::SendBackward)
    }),
    ("to-back", Needs::One, |c| {
        c.view.arrange_object(ArrangeOrder::SendToBack)
    }),
    ("turn-left", Needs::One, |c| c.view.turn_object(-90.0)),
    ("turn-right", Needs::One, |c| c.view.turn_object(90.0)),
    ("flip-across", Needs::Picture, |c| c.view.flip_object(true)),
    ("flip-down", Needs::Picture, |c| c.view.flip_object(false)),
    ("cut", Needs::Any, |c| {
        c.view.copy_objects(true);
    }),
    ("copy", Needs::Any, |c| {
        c.view.copy_objects(false);
    }),
    ("paste", Needs::Copied, |c| c.view.paste_objects()),
    ("duplicate", Needs::Any, |c| c.view.duplicate_objects()),
    ("delete", Needs::Any, |c| c.view.delete_objects()),
    ("place-on-pages", Needs::Any, Commands::ask_pages),
    ("join", Needs::Texts, |c| c.view.join_text_boxes()),
    ("split", Needs::Text, Commands::ask_split),
    ("remove-kerning", Needs::Text, |c| c.view.remove_kerning()),
    ("outlines", Needs::Text, |c| c.view.text_to_outlines()),
    ("crop", Needs::Picture, |c| c.view.start_crop()),
    ("apply-crop", Needs::Crop, |c| c.view.apply_crop()),
    ("cancel-crop", Needs::Crop, |c| c.view.cancel_crop()),
    ("remove-crop", Needs::Picture, |c| c.view.remove_crop()),
    ("replace-picture", Needs::Picture, Commands::ask_replacement),
    ("save-picture", Needs::Picture, Commands::save_picture),
    ("copy-picture", Needs::Picture, |c| c.view.copy_picture()),
    ("edit-outside", Needs::Picture, |c| {
        c.view.edit_picture_outside(&c.window)
    }),
    ("clear-guides", Needs::Any, |c| {
        c.view.clear_guides(Some(c.view.current_page()))
    }),
    ("clear-all-guides", Needs::Any, |c| {
        c.view.clear_guides(None)
    }),
];

/// What the commands work on.
struct Commands {
    window: adw::ApplicationWindow,
    view: Rc<PageView>,
}

/// The object tool's part of the toolbar.
pub struct ObjectBar {
    pub buttons: [gtk::Widget; 3],
    group: gio::SimpleActionGroup,
    view: Rc<PageView>,
    arrange: gtk::MenuButton,
    more: gtk::MenuButton,
    numbers: Numbers,
}

/// The rows with the selection's place and size.
struct Numbers {
    syncing: Rc<Cell<bool>>,
    unit: Rc<Cell<RulerUnit>>,
    /// Left, top, width, height.
    boxes: [adw::SpinRow; 4],
    angle: adw::SpinRow,
    slant: adw::SpinRow,
    slanted: Rc<Cell<f64>>,
    opacity: adw::SpinRow,
}

/// The commands with words, as the toolbar's menu and the right-click menu list them.
pub fn menu(info: &ObjectInfo) -> gio::Menu {
    let menu = gio::Menu::new();
    let section = |items: &[(&str, &str)]| {
        let part = gio::Menu::new();
        for (label, action) in items {
            part.append(Some(label), Some(&format!("obj.{action}")));
        }
        menu.append_section(None, &part);
    };
    if info.cropping {
        section(&[("Apply Crop", "apply-crop"), ("Cancel Crop", "cancel-crop")]);
        return menu;
    }
    section(&[
        ("Cut", "cut"),
        ("Copy", "copy"),
        ("Paste", "paste"),
        ("Duplicate", "duplicate"),
        ("Place on Pages…", "place-on-pages"),
        ("Delete", "delete"),
    ]);
    section(&[
        ("Bring to Front", "to-front"),
        ("Bring Forward", "forward"),
        ("Send Backward", "backward"),
        ("Send to Back", "to-back"),
    ]);
    if info.paragraphs > 0 {
        section(&[
            ("Join Text Boxes", "join"),
            ("Split Text Box…", "split"),
            ("Remove Uneven Letter Gaps", "remove-kerning"),
            ("Turn Text into Shapes", "outlines"),
        ]);
    }
    if info.pictures > 0 {
        section(&[
            ("Crop", "crop"),
            ("Remove Crop", "remove-crop"),
            ("Replace Picture…", "replace-picture"),
            ("Save Picture As…", "save-picture"),
            ("Copy Picture to Clipboard", "copy-picture"),
            ("Edit in Another Program…", "edit-outside"),
        ]);
    }
    menu
}

pub fn build(window: &adw::ApplicationWindow, view: &Rc<PageView>) -> Rc<ObjectBar> {
    let commands = Rc::new(Commands {
        window: window.clone(),
        view: view.clone(),
    });
    let group = gio::SimpleActionGroup::new();
    for (name, _, run) in COMMANDS {
        let action = gio::SimpleAction::new(name, None);
        let c = commands.clone();
        action.connect_activate(move |_, _| run(&c));
        group.add_action(&action);
    }
    window.insert_action_group("obj", Some(&group));

    let select = gtk::ToggleButton::builder()
        .icon_name("redsnout-select-objects-symbolic")
        .tooltip_text("Select objects")
        .action_name("win.select-objects")
        .build();
    select.update_property(&[gtk::accessible::Property::Label("Select objects")]);

    let (arrange, numbers) = arrange_button(view);
    // A menu that closes gives the keys back to the page.
    let give_back = |button: &gtk::MenuButton| {
        let v = view.clone();
        button.connect_active_notify(move |button| {
            if !button.is_active() {
                let v = v.clone();
                glib::idle_add_local_once(move || v.focus_objects());
            }
        });
    };
    let more = gtk::MenuButton::builder()
        .icon_name("view-more-horizontal-symbolic")
        .tooltip_text("Object actions")
        .sensitive(false)
        .build();
    more.update_property(&[gtk::accessible::Property::Label("Object actions")]);
    give_back(&arrange);
    give_back(&more);
    let v = view.clone();
    more.set_create_popup_func(move |button| {
        button.set_menu_model(Some(&menu(&v.object_info())));
    });

    Rc::new(ObjectBar {
        buttons: [
            select.upcast(),
            arrange.clone().upcast(),
            more.clone().upcast(),
        ],
        group,
        view: view.clone(),
        arrange,
        more,
        numbers,
    })
}

/// The popover with the filter, the line-up buttons and the exact numbers.
fn arrange_button(view: &Rc<PageView>) -> (gtk::MenuButton, Numbers) {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .width_request(340)
        .build();

    let filter = adw::ComboRow::builder()
        .title("Select")
        .model(&gtk::StringList::new(
            &ObjectFilter::ALL.map(ObjectFilter::label),
        ))
        .build();
    let v = view.clone();
    filter.connect_selected_notify(move |row| {
        if let Some(f) = ObjectFilter::ALL.get(row.selected() as usize) {
            v.set_object_filter(*f);
        }
    });
    content.append(&crate::window::settings_group(&[filter.upcast()]));

    let rows: [&[(&str, &str, &str)]; 4] = [
        &[
            (
                "redsnout-object-left-symbolic",
                "Line up left edges",
                "align-left",
            ),
            (
                "redsnout-object-center-symbolic",
                "Line up centres, side to side",
                "align-center",
            ),
            (
                "redsnout-object-right-symbolic",
                "Line up right edges",
                "align-right",
            ),
            (
                "redsnout-object-top-symbolic",
                "Line up top edges",
                "align-top",
            ),
            (
                "redsnout-object-middle-symbolic",
                "Line up middles, top to bottom",
                "align-middle",
            ),
            (
                "redsnout-object-bottom-symbolic",
                "Line up bottom edges",
                "align-bottom",
            ),
        ],
        &[
            (
                "redsnout-page-across-symbolic",
                "Centre on the page, side to side",
                "center-across",
            ),
            (
                "redsnout-page-down-symbolic",
                "Centre on the page, top to bottom",
                "center-down",
            ),
            (
                "redsnout-spread-across-symbolic",
                "Same gaps, side to side",
                "distribute-across",
            ),
            (
                "redsnout-spread-down-symbolic",
                "Same gaps, top to bottom",
                "distribute-down",
            ),
            (
                "redsnout-same-width-symbolic",
                "Same width as the first one",
                "same-width",
            ),
            (
                "redsnout-same-height-symbolic",
                "Same height as the first one",
                "same-height",
            ),
        ],
        &[
            ("go-top-symbolic", "Bring to front", "to-front"),
            ("go-up-symbolic", "Bring forward", "forward"),
            ("go-down-symbolic", "Send backward", "backward"),
            ("go-bottom-symbolic", "Send to back", "to-back"),
        ],
        &[
            ("object-rotate-left-symbolic", "Turn left", "turn-left"),
            ("object-rotate-right-symbolic", "Turn right", "turn-right"),
            (
                "object-flip-horizontal-symbolic",
                "Mirror left to right",
                "flip-across",
            ),
            (
                "object-flip-vertical-symbolic",
                "Mirror top to bottom",
                "flip-down",
            ),
        ],
    ];
    for row in rows {
        let line = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        for (icon, label, action) in row {
            line.append(&icon_button(icon, label, &format!("obj.{action}")));
        }
        content.append(&line);
    }

    let numbers = numbers(view);
    let place: Vec<gtk::Widget> = numbers.boxes.iter().map(|r| r.clone().upcast()).collect();
    content.append(&crate::window::settings_group(&place));
    content.append(&crate::window::settings_group(&[
        numbers.angle.clone().upcast(),
        numbers.slant.clone().upcast(),
        numbers.opacity.clone().upcast(),
    ]));

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(640)
        .child(&content)
        .build();
    let button = gtk::MenuButton::builder()
        .icon_name("redsnout-object-left-symbolic")
        .tooltip_text("Arrange objects")
        .popover(&gtk::Popover::builder().child(&scroll).build())
        .sensitive(false)
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Arrange objects")]);
    (button, numbers)
}

fn numbers(view: &Rc<PageView>) -> Numbers {
    let syncing = Rc::new(Cell::new(false));
    let unit = Rc::new(Cell::new(RulerUnit::default()));
    let spin = |title: &str, (low, high, step): (f64, f64, f64), digits: u32| {
        let row = adw::SpinRow::with_range(low, high, step);
        row.set_title(title);
        row.set_digits(digits);
        row
    };
    let boxes = ["Left", "Top", "Width", "Height"].map(|t| spin(t, (-20_000.0, 20_000.0, 1.0), 2));
    for (n, row) in boxes.iter().enumerate() {
        let (v, sync, unit) = (view.clone(), syncing.clone(), unit.clone());
        row.connect_value_notify(move |row| {
            if sync.get() {
                return;
            }
            let value = unit.get().to_points(row.value());
            let mut r = v.object_info().rect;
            match n {
                0 => (r[0], r[2]) = (value, value + r[2] - r[0]),
                1 => (r[1], r[3]) = (value, value + r[3] - r[1]),
                2 => r[2] = r[0] + value.max(1.0),
                _ => r[3] = r[1] + value.max(1.0),
            }
            v.place_object(r);
        });
    }
    let angle = spin("Turned (°)", (-180.0, 180.0, 1.0), 1);
    let (v, sync) = (view.clone(), syncing.clone());
    angle.connect_value_notify(move |row| {
        if !sync.get() {
            v.set_object_angle(row.value());
        }
    });
    let slant = spin("Slant (°)", (-60.0, 60.0, 1.0), 1);
    let slanted = Rc::new(Cell::new(0.0_f64));
    let (v, sync, last) = (view.clone(), syncing.clone(), slanted.clone());
    slant.connect_value_notify(move |row| {
        if !sync.get() {
            // The picture is slanted already: only what is missing is added.
            let tan = |deg: f64| deg.to_radians().tan();
            let by = (tan(row.value()) - tan(last.get())).atan().to_degrees();
            last.set(row.value());
            v.shear_object(by, 0.0);
        }
    });
    let opacity = spin("Opacity (%)", (0.0, 100.0, 5.0), 0);
    let (v, sync) = (view.clone(), syncing.clone());
    opacity.connect_value_notify(move |row| {
        if !sync.get() {
            v.set_picture_opacity(row.value() / 100.0);
        }
    });
    Numbers {
        syncing,
        unit,
        boxes,
        angle,
        slant,
        slanted,
        opacity,
    }
}

/// The switches for the rulers and the grid, for the View button's popover.
pub fn view_settings(
    view: &Rc<PageView>,
    bar: &Rc<ObjectBar>,
    settings: &Rc<RefCell<Settings>>,
) -> gtk::Widget {
    let apply: Rc<dyn Fn()> = {
        let (view, bar, settings) = (view.clone(), bar.clone(), settings.clone());
        Rc::new(move || {
            let s = settings.borrow();
            let unit = RulerUnit::from_name(s.ruler_unit());
            view.show_rulers(s.show_rulers());
            view.set_ruler_unit(unit);
            view.set_grid(GridConfig {
                visible: s.show_grid(),
                snap: s.snap_to_grid(),
                spacing_pt: s.grid_spacing_pt(),
                ..GridConfig::default()
            });
            bar.set_unit(unit);
        })
    };
    let keep = {
        let (apply, settings) = (apply.clone(), settings.clone());
        move |change: &dyn Fn(&mut Settings)| {
            change(&mut settings.borrow_mut());
            apply();
            if let Err(e) = settings.borrow().save() {
                eprintln!("redsnout-editor: could not save the settings: {e}");
            }
        }
    };
    let (rulers_on, grid_on, snap_on, unit_now, spacing_now) = {
        let s = settings.borrow();
        (
            s.show_rulers(),
            s.show_grid(),
            s.snap_to_grid(),
            RulerUnit::from_name(s.ruler_unit()),
            s.grid_spacing_pt(),
        )
    };
    let switch = |title: &str, on: bool, set: fn(&mut Settings, bool)| {
        let row = adw::SwitchRow::builder().title(title).active(on).build();
        let keep = keep.clone();
        row.connect_active_notify(move |row| {
            let on = row.is_active();
            keep(&|s| set(s, on));
        });
        row
    };
    let rulers = switch("Rulers", rulers_on, Settings::set_show_rulers);
    let grid = switch("Grid", grid_on, Settings::set_show_grid);
    let snap = switch("Snap to grid", snap_on, Settings::set_snap_to_grid);

    let spacing = adw::SpinRow::with_range(1.0, 100.0, 1.0);
    spacing.set_title("Grid spacing (mm)");
    spacing.set_value(RulerUnit::Millimeters.of_points(spacing_now));
    {
        let keep = keep.clone();
        spacing.connect_value_notify(move |row| {
            let pt = RulerUnit::Millimeters.to_points(row.value());
            keep(&|s| s.set_grid_spacing_pt(pt));
        });
    }
    let unit = adw::ComboRow::builder()
        .title("Unit")
        .model(&gtk::StringList::new(&RulerUnit::ALL.map(RulerUnit::label)))
        .build();
    let at = RulerUnit::ALL.iter().position(|u| *u == unit_now);
    unit.set_selected(at.and_then(|i| u32::try_from(i).ok()).unwrap_or(0));
    unit.connect_selected_notify(move |row| {
        if let Some(u) = RulerUnit::ALL.get(row.selected() as usize) {
            keep(&|s| s.set_ruler_unit(u.short()));
        }
    });
    let clear = adw::ButtonRow::builder()
        .title("Remove All Guides")
        .action_name("obj.clear-all-guides")
        .build();
    apply();
    crate::window::settings_group(&[
        rulers.upcast(),
        unit.upcast(),
        grid.upcast(),
        spacing.upcast(),
        snap.upcast(),
        clear.upcast(),
    ])
    .upcast()
}

impl ObjectBar {
    /// The buttons and numbers follow the selection.
    pub fn refresh(&self) {
        let on = self.view.object_mode();
        let info = self.view.object_info();
        let copied = on && self.view.can_paste_objects();
        for (name, needs, _) in COMMANDS {
            if let Some(action) = self
                .group
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                let guides = name.starts_with("clear-");
                action.set_enabled(guides || (on && needs.met(&info, copied)));
            }
        }
        self.arrange.set_sensitive(on);
        self.more.set_sensitive(on && (info.count > 0 || copied));
        let n = &self.numbers;
        let one = info.count == 1;
        for row in &n.boxes[..2] {
            row.set_sensitive(info.count > 0);
        }
        n.boxes[2].set_sensitive(one);
        // A paragraph is as tall as its rows need.
        n.boxes[3].set_sensitive(one && info.paragraphs == 0);
        n.angle.set_sensitive(one);
        n.slant.set_sensitive(one && info.pictures == 1);
        n.opacity.set_sensitive(one && info.pictures == 1);
        n.syncing.set(true);
        let r = info.rect;
        for (row, pt) in n.boxes.iter().zip([r[0], r[1], r[2] - r[0], r[3] - r[1]]) {
            row.set_value(n.unit.get().of_points(pt));
        }
        n.angle.set_value(info.angle);
        // Slanting a picture turns none of its numbers, so the row starts again at nothing
        // when another object is picked.
        if !one {
            n.slanted.set(0.0);
            n.slant.set_value(0.0);
        }
        n.opacity.set_value(info.opacity.unwrap_or(1.0) * 100.0);
        n.syncing.set(false);
    }

    /// The numbers are shown in this unit.
    pub fn set_unit(&self, unit: RulerUnit) {
        self.numbers.unit.set(unit);
        for (row, title) in self
            .numbers
            .boxes
            .iter()
            .zip(["Left", "Top", "Width", "Height"])
        {
            row.set_title(&format!("{title} ({})", unit.short()));
        }
        self.refresh();
    }
}

impl Commands {
    /// Asks which pages get a copy of the selection.
    fn ask_pages(&self) {
        let entry = adw::EntryRow::builder()
            .title("Pages, for example 1-5, 8, odd or all")
            .text("all")
            .build();
        let dialog = adw::AlertDialog::builder()
            .heading("Place on Pages")
            .body("Puts a copy in the same place on each of these pages.")
            .extra_child(&crate::window::settings_group(&[entry.clone().upcast()]))
            .default_response("place")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("place", "Place")]);
        dialog.set_response_appearance("place", adw::ResponseAppearance::Suggested);
        let total = self.view.page_count();
        let d = dialog.clone();
        entry.connect_changed(move |entry| {
            let good = canvas::parse_page_range(&entry.text(), total).is_ok();
            d.set_response_enabled("place", good);
            if good {
                entry.remove_css_class("error");
            } else {
                entry.add_css_class("error");
            }
        });
        let view = self.view.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                view.focus_objects();
                if response == "place"
                    && let Ok(pages) = canvas::parse_page_range(&entry.text(), total)
                {
                    view.place_on_pages(&pages);
                }
            },
        );
    }

    /// Asks where to cut the paragraph: a slider moves the cut, the two parts are shown.
    fn ask_split(&self) {
        let Some(text) = self.view.object_text() else {
            return;
        };
        let letters: Vec<char> = text.chars().collect();
        if letters.len() < 2 {
            self.view.notify("This text box is too short to split.");
            return;
        }
        let part = || {
            gtk::Label::builder()
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .xalign(0.0)
                .lines(4)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .margin_top(9)
                .margin_bottom(9)
                .margin_start(12)
                .margin_end(12)
                .build()
        };
        let (first, second) = (part(), part());
        let card = |label: &gtk::Label| {
            let card = gtk::Box::builder().css_classes(["card"]).build();
            card.append(label);
            card
        };
        let slider = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            1.0,
            (letters.len() - 1) as f64,
            1.0,
        );
        slider.update_property(&[gtk::accessible::Property::Label("Where to split")]);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        for w in [
            card(&first).upcast_ref::<gtk::Widget>(),
            slider.upcast_ref(),
            card(&second).upcast_ref(),
        ] {
            content.append(w);
        }
        let show = {
            let letters = letters.clone();
            move |at: usize| {
                let (a, b) = letters.split_at(at.clamp(1, letters.len() - 1));
                first.set_text(a.iter().collect::<String>().trim());
                second.set_text(b.iter().collect::<String>().trim());
            }
        };
        let starts = starts_of_words(&letters);
        let s = show.clone();
        let words = starts.clone();
        slider.connect_value_changed(move |scale| {
            s(nearest(&words, scale.value() as usize));
        });
        let middle = nearest(&starts, letters.len() / 2);
        slider.set_value(middle as f64);
        show(middle);

        let dialog = adw::AlertDialog::builder()
            .heading("Split Text Box")
            .extra_child(&content)
            .default_response("split")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("split", "Split")]);
        dialog.set_response_appearance("split", adw::ResponseAppearance::Suggested);
        let view = self.view.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                view.focus_objects();
                if response == "split" {
                    view.split_text_box(nearest(&starts, slider.value() as usize));
                }
            },
        );
    }

    fn ask_replacement(&self) {
        let view = self.view.clone();
        crate::window::open_picture(&self.window, "Replace Picture", move |name, bytes| {
            view.replace_picture(name, bytes);
        });
    }

    fn save_picture(&self) {
        let Some((ending, bytes)) = self.view.picture_file() else {
            return;
        };
        let dialog = gtk::FileDialog::builder()
            .title("Save Picture As")
            .modal(true)
            .initial_name(format!("picture.{ending}"))
            .build();
        let view = self.view.clone();
        dialog.save(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                let Some(path) = result.ok().and_then(|f| f.path()) else {
                    return;
                };
                let name = path.file_name().map_or_else(
                    || "the picture".to_owned(),
                    |n| n.to_string_lossy().into_owned(),
                );
                match glib::file_set_contents(&path, &bytes) {
                    Ok(()) => view.notify(&format!("Saved {name}")),
                    Err(e) => view.notify(&format!("Could not save {name}: {e}")),
                }
            },
        );
    }
}

/// Where the words of a text start, except the first; every letter when it is one word.
fn starts_of_words(letters: &[char]) -> Vec<usize> {
    let starts: Vec<usize> = (1..letters.len())
        .filter(|&i| letters[i - 1].is_whitespace() && !letters[i].is_whitespace())
        .collect();
    if starts.is_empty() {
        (1..letters.len()).collect()
    } else {
        starts
    }
}

fn nearest(places: &[usize], to: usize) -> usize {
    places
        .iter()
        .copied()
        .min_by_key(|p| p.abs_diff(to))
        .unwrap_or(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_split_between_words() {
        let letters: Vec<char> = "one two  three".chars().collect();
        assert_eq!(starts_of_words(&letters), [4, 9]);
        assert_eq!(nearest(&starts_of_words(&letters), 6), 4);
        assert_eq!(nearest(&starts_of_words(&letters), 14), 9);
        let word: Vec<char> = "word".chars().collect();
        assert_eq!(starts_of_words(&word), [1, 2, 3]);
    }

    #[test]
    fn commands_need_the_right_selection() {
        let two = ObjectInfo {
            count: 2,
            paragraphs: 2,
            ..ObjectInfo::default()
        };
        assert!(Needs::Texts.met(&two, false));
        assert!(!Needs::Text.met(&two, false));
        assert!(!Needs::Three.met(&two, false));
        assert!(!Needs::Copied.met(&two, false));
        let mixed = ObjectInfo {
            count: 3,
            paragraphs: 2,
            pictures: 1,
            ..ObjectInfo::default()
        };
        assert!(!Needs::Texts.met(&mixed, false));
        assert!(Needs::Three.met(&mixed, false));
    }
}
