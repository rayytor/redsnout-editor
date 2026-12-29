//! The main menu at the end of the header bar (GNOME HIG, "Primary menus"), the About dialog
//! and the keyboard shortcuts dialog it opens.

use adw::prelude::*;
use gtk::gio;

/// The menu button: Print… (in the reader only), Keyboard Shortcuts and About Redsnout Editor. F10
/// opens it.
pub fn button(with_print: bool) -> gtk::MenuButton {
    let menu = gio::Menu::new();
    if with_print {
        let section = gio::Menu::new();
        section.append(Some("Print…"), Some("win.print"));
        menu.append_section(None, &section);
    }
    let standard = gio::Menu::new();
    standard.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    standard.append(Some("About Redsnout Editor"), Some("win.about"));
    menu.append_section(None, &standard);
    let button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .tooltip_text("Main Menu")
        .build();
    button.update_property(&[gtk::accessible::Property::Label("Main Menu")]);
    button
}

/// The About dialog: icon, name, version and licence, the last two as Cargo.toml has them.
pub fn show_about(parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::AboutDialog::builder()
        .application_name("Redsnout Editor")
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .license_type(gtk::License::Custom)
        .license(concat!("Licensed under ", env!("CARGO_PKG_LICENSE"), "."))
        .build();
    dialog.present(Some(parent));
}

/// Every key Redsnout Editor has, in the groups they work in.
const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "General",
        &[
            ("New Document", "<Control>n"),
            ("New Document With Page Settings", "<Control><Shift>n"),
            ("Add PDF to the Library, or Open Another PDF", "<Control>o"),
            ("Search", "<Control>f"),
            ("Select All Documents in the Library", "<Control>a"),
            ("Close Document", "<Control>w"),
            ("Quit", "<Control>q"),
            ("Fullscreen", "F11"),
            ("Main Menu", "F10"),
            ("Keyboard Shortcuts", "<Control>question"),
        ],
    ),
    (
        "Reading",
        &[
            ("Back to the Library", "<Alt>Left"),
            ("Side Panel", "F9"),
            ("Organize Pages", "<Control><Shift>o"),
            ("Zoom In", "<Control>plus"),
            ("Zoom Out", "<Control>minus"),
            ("Fit to Window", "<Control>0"),
            ("First Page", "<Control>Home"),
            ("Last Page", "<Control>End"),
            ("Find and Replace", "<Control>h"),
            ("Print", "<Control>p"),
            ("Save", "<Control>s"),
            ("Save As", "<Control><Shift>s"),
        ],
    ),
    (
        "Editing Text",
        &[
            ("Undo", "<Control>z"),
            ("Redo", "<Control><Shift>z <Control>y"),
            ("Cut", "<Control>x"),
            ("Copy", "<Control>c"),
            ("Paste", "<Control>v"),
            ("Paste Text Only", "<Control><Shift>v"),
            ("Select All", "<Control>a"),
            ("Copy Formatting", "<Control><Alt>c"),
            ("Apply Formatting", "<Control><Alt>v"),
            ("Insert Link", "<Control>k"),
            ("Bold", "<Control>b"),
            ("Italic", "<Control>i"),
            ("Underline", "<Control>u"),
            ("Strikethrough", "<Control><Shift>x <Alt><Shift>5"),
            ("Superscript", "<Control>period"),
            ("Subscript", "<Control>comma"),
            ("Increase Font Size", "<Control><Shift>period"),
            ("Decrease Font Size", "<Control><Shift>comma"),
            ("Clear Formatting", "<Control>backslash"),
            ("Align Left", "<Control>l <Control><Shift>l"),
            ("Center", "<Control>e <Control><Shift>e"),
            ("Align Right", "<Control>r <Control><Shift>r"),
            ("Justify", "<Control>j <Control><Shift>j"),
            ("Increase Indent", "<Control>m <Control>bracketright"),
            ("Decrease Indent", "<Control><Shift>m <Control>bracketleft"),
            ("Tab, or Indent a List Item", "Tab"),
            ("Remove Indent", "<Shift>Tab"),
            ("Delete Word Before", "<Control>BackSpace"),
            ("Delete Word After", "<Control>Delete"),
            ("Previous or Next Word", "<Control>Left <Control>Right"),
            ("Previous or Next Paragraph", "<Control>Up <Control>Down"),
            ("Start or End of the Text", "<Control>Home <Control>End"),
            ("A Screen Up or Down", "Page_Up Page_Down"),
            ("Stop Editing", "Escape"),
        ],
    ),
    (
        "Pictures and Shapes",
        &[
            ("Select All", "<Control>a"),
            ("Cut", "<Control>x"),
            ("Copy", "<Control>c"),
            ("Paste", "<Control>v"),
            ("Duplicate", "<Control>d"),
            ("Move by One Point", "Left Right Up Down"),
            (
                "Move by Ten Points",
                "<Shift>Left <Shift>Right <Shift>Up <Shift>Down",
            ),
            ("Delete", "Delete"),
            ("Deselect", "Escape"),
        ],
    ),
    (
        "Organize Pages",
        &[
            ("Delete Selected Pages", "Delete"),
            ("Close Organize Pages", "Escape"),
        ],
    ),
];

/// The keyboard shortcuts dialog.
pub fn show_shortcuts(parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::ShortcutsDialog::new();
    for (title, items) in SHORTCUTS {
        let section = adw::ShortcutsSection::new(Some(title));
        for (name, keys) in *items {
            section.add(adw::ShortcutsItem::new(name, keys));
        }
        dialog.add(section);
    }
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each shortcut is written the way GTK reads it: modifiers in angle brackets, then the
    /// name of a key.
    #[test]
    fn every_shortcut_is_a_real_key() {
        for (_, items) in SHORTCUTS {
            for (name, keys) in *items {
                for key in keys.split(' ') {
                    let mut rest = key;
                    while let Some(after) = ["<Control>", "<Shift>", "<Alt>"]
                        .iter()
                        .find_map(|m| rest.strip_prefix(m))
                    {
                        rest = after;
                    }
                    assert!(
                        gtk::gdk::Key::from_name(rest).is_some(),
                        "{name}: {key} is not a key"
                    );
                }
            }
        }
    }
}
