//! Redsnout Editor: a simple PDF editor for GNOME.

mod batch;
mod canvas;
mod cover;
mod editing;
mod flight;
mod fontnote;
mod headfoot;
mod library;
mod links;
mod lock;
mod mainmenu;
mod newdoc;
mod objectbar;
mod organize;
mod pagemap;
mod pages;
mod pagesetup;
mod peek;
mod pictures;
mod preview;
mod print;
mod propedit;
mod props;
mod reader;
mod refind;
mod search;
mod settings;
mod shelf;
mod sidebar;
mod span;
mod spellcheck;
#[cfg(test)]
mod testpdf;
mod thumbs;
mod trace;
mod window;

use std::cell::OnceCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

const APP_ID: &str = "io.github.rayytor.RedsnoutEditor";

/// The accent colour, always GNOME's default blue (#3584e4): Ubuntu sets its own (orange)
/// for every app and changes libadwaita's named blue too, and Redsnout Editor keeps the stock
/// GNOME look.
pub const ACCENT: gdk::RGBA = gdk::RGBA::new(
    0x35 as f32 / 255.0,
    0x84 as f32 / 255.0,
    0xe4 as f32 / 255.0,
    1.0,
);

fn main() -> glib::ExitCode {
    // Redsnout Editor's own icons (the picture buttons), built in by build.rs.
    gio::resources_register_include!("redsnout-editor.gresource").expect("built-in icons");
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|app| {
        // GNOME's own icons, whatever icon theme the system has chosen (Ubuntu: Yaru).
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_icon_theme_name(Some("Adwaita"));
        }
        load_css();
        load_gnome_stylesheet();
        fit_color_dialogs();
        app.set_accels_for_action("win.new-doc", &["<Control>n"]);
        app.set_accels_for_action("win.new-doc-setup", &["<Control><Shift>n"]);
        app.set_accels_for_action("win.add", &["<Control>o"]);
        app.set_accels_for_action("win.search", &["<Control>f"]);
        app.set_accels_for_action("win.replace", &["<Control>h"]);
        app.set_accels_for_action("win.back", &["<Alt>Left"]);
        app.set_accels_for_action("win.panel", &["F9"]);
        app.set_accels_for_action("win.organize", &["<Control><Shift>o"]);
        app.set_accels_for_action(
            "win.zoom-in",
            &["<Control>plus", "<Control>equal", "<Control>KP_Add"],
        );
        app.set_accels_for_action("win.zoom-out", &["<Control>minus", "<Control>KP_Subtract"]);
        app.set_accels_for_action("win.zoom-fit", &["<Control>0"]);
        app.set_accels_for_action("win.save", &["<Control>s"]);
        app.set_accels_for_action("win.save-as", &["<Control><Shift>s"]);
        app.set_accels_for_action("win.print", &["<Control>p"]);
        app.set_accels_for_action("win.undo", &["<Control>z"]);
        app.set_accels_for_action("win.redo", &["<Control><Shift>z", "<Control>y"]);
        app.set_accels_for_action("win.copy-format", &["<Control><Alt>c"]);
        app.set_accels_for_action("win.paste-format", &["<Control><Alt>v"]);
        app.set_accels_for_action("win.link", &["<Control>k"]);
        app.set_accels_for_action("win.bold", &["<Control>b"]);
        app.set_accels_for_action("win.italic", &["<Control>i"]);
        app.set_accels_for_action("win.underline", &["<Control>u"]);
        // Google Docs' keys work beside Redsnout Editor's own. With Shift held a digit or a mark key
        // gives another character, and GTK compares that one: Shift+5 is "%", Shift+. is ">"
        // (":" on the Turkish layout), Shift+, is "<" (";" there).
        app.set_accels_for_action(
            "win.strikethrough",
            &["<Control><Shift>x", "<Alt><Shift>percent", "<Alt><Shift>5"],
        );
        app.set_accels_for_action(
            "win.larger",
            &["<Control><Shift>greater", "<Control><Shift>colon"],
        );
        app.set_accels_for_action(
            "win.smaller",
            &["<Control><Shift>less", "<Control><Shift>semicolon"],
        );
        app.set_accels_for_action("win.clear-formatting", &["<Control>backslash"]);
        app.set_accels_for_action("win.superscript", &["<Control>period"]);
        app.set_accels_for_action("win.subscript", &["<Control>comma"]);
        // Ctrl+L, E, R and J align the text as in word processors; the select tool, which had
        // Ctrl+E, has no key of its own.
        app.set_accels_for_action("win.align::left", &["<Control>l", "<Control><Shift>l"]);
        app.set_accels_for_action("win.align::center", &["<Control>e", "<Control><Shift>e"]);
        app.set_accels_for_action("win.align::right", &["<Control>r", "<Control><Shift>r"]);
        app.set_accels_for_action("win.align::justify", &["<Control>j", "<Control><Shift>j"]);
        app.set_accels_for_action("win.close-doc", &["<Control>w"]);
        app.set_accels_for_action("win.quit", &["<Control>q"]);
        app.set_accels_for_action("win.fullscreen", &["F11"]);
        app.set_accels_for_action("win.indent", &["<Control>m", "<Control>bracketright"]);
        app.set_accels_for_action(
            "win.outdent",
            &["<Control><Shift>m", "<Control>bracketleft"],
        );
        app.set_accels_for_action("win.shortcuts", &["<Control>question"]);
    });
    // There is only ever one window.
    let window: Rc<OnceCell<window::Window>> = Rc::default();
    let shown = window.clone();
    app.connect_activate(move |app| {
        shown.get_or_init(|| window::Window::new(app)).present();
    });
    app.connect_open(move |app, files, _hint| {
        let window = window.get_or_init(|| window::Window::new(app));
        window.present();
        window.open_files(files);
    });
    app.run()
}

/// GNOME's own libadwaita stylesheet, loaded over the one Ubuntu's patched libadwaita uses
/// (Yaru colours). It is a local file, `local/adwaita-gtk.css` in the source folder, kept
/// out of git; without it the program carries on with the system's stylesheet.
///
/// The stylesheet has its dark and high-contrast parts behind media queries; they follow
/// the system's choice as libadwaita reports it.
fn load_gnome_stylesheet() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/local/adwaita-gtk.css");
    let Some(display) = gdk::Display::default() else {
        return;
    };
    if !std::path::Path::new(path).is_file() {
        return;
    }
    let css = gtk::CssProvider::new();
    let style = adw::StyleManager::default();
    let follow = {
        let css = css.clone();
        move |style: &adw::StyleManager| {
            css.set_prefers_color_scheme(if style.is_dark() {
                gtk::InterfaceColorScheme::Dark
            } else {
                gtk::InterfaceColorScheme::Light
            });
            css.set_prefers_contrast(if style.is_high_contrast() {
                gtk::InterfaceContrast::More
            } else {
                gtk::InterfaceContrast::NoPreference
            });
        }
    };
    follow(&style);
    let again = follow.clone();
    style.connect_dark_notify(move |s| again(s));
    style.connect_high_contrast_notify(move |s| follow(s));
    css.load_from_path(path);
    // Above the system's stylesheet, below Redsnout Editor's own rules.
    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_THEME + 1,
    );
}

/// The only custom styling: the accent is always GNOME's blue ([`ACCENT`]) and the font
/// always Adwaita Sans (at the system's size); pages are white sheets with a soft shadow,
/// also before their picture is drawn; the text colours are round buttons filled with their
/// colour; the grid of covers has no padding or hover tint around its cells (the cards in it
/// have their own), nor the grid of pages padding (its cells meet, to drop pages between); the badge that marks a cover as removable and the page label of the preview card are round; the Continue button in the
/// library is filled up to how far the document has been read. Everything else is stock
/// libadwaita.
/// GTK's colour dialog (the custom colour of the text colours, the outline colour) puts
/// its colour editor in a scroller at most 262 pixels high, while the editor is about 350
/// high: its colour field was cut off at the bottom behind a scrollbar, and the window did
/// not grow. Each colour dialog that opens lets the scroller take the editor's full height.
fn fit_color_dialogs() {
    gtk::Window::toplevels().connect_items_changed(|list, position, _removed, added| {
        for i in position..position + added {
            let Some(window) = list.item(i).and_downcast::<gtk::Window>() else {
                continue;
            };
            if window.type_().name() != "GtkColorChooserDialog" {
                continue;
            }
            // The window is listed while it is still being made: its parts are there once
            // the main loop runs again.
            glib::idle_add_local_once(move || {
                let mut todo = vec![window.upcast::<gtk::Widget>()];
                while let Some(widget) = todo.pop() {
                    if let Some(scroller) = widget.downcast_ref::<gtk::ScrolledWindow>() {
                        // Without a vertical scrollbar the scroller is as high as what it
                        // shows, and the window grows when the editor opens.
                        scroller.set_max_content_height(-1);
                        scroller.set_vscrollbar_policy(gtk::PolicyType::Never);
                    }
                    let mut child = widget.first_child();
                    while let Some(c) = child {
                        child = c.next_sibling();
                        todo.push(c);
                    }
                }
            });
        }
    });
}

fn load_css() {
    let mut rules = String::from(
        "@define-color accent_bg_color #3584e4;\n\
         :root { --accent-bg-color: #3584e4; }\n\
         window, tooltip { font-family: \"Adwaita Sans\"; }\n\
         .page { background-color: white; box-shadow: 0 1px 4px alpha(black, 0.35); }\n\
         .swatch { min-width: 24px; min-height: 24px; padding: 0; }\n\
         flowbox.cover-grid > flowboxchild, flowbox.cover-grid > flowboxchild:hover, \
             flowbox.cover-grid > flowboxchild:active \
             { padding: 0; border-radius: 0; background: none; }\n\
         gridview.page-grid > child { padding: 0; }\n\
         .remove-badge { border-radius: 50%; padding: 4px; margin: 6px; }\n\
         button.card.picked { outline: 3px solid var(--accent-bg-color); outline-offset: -3px; }\n\
         .folder-tile.drop-hover { outline: 2px solid var(--accent-bg-color); \
             outline-offset: -2px; \
             background-color: color-mix(in srgb, var(--accent-bg-color) 25%, transparent); }\n\
         .hover-card { border-radius: 12px; background-color: @popover_bg_color; color: @popover_fg_color; }\n\
         button.tag-chip { padding: 3px 12px; min-height: 0; border-radius: 999px; background-color: alpha(currentColor, 0.1); }\n\
         button.tag-chip:hover { background-color: alpha(currentColor, 0.18); }\n\
         .subject-field { border-radius: 6px; background-color: alpha(currentColor, 0.1); }\n\
         .subject-field:focus-within { outline: 2px solid var(--accent-color); outline-offset: -2px; }\n\
         .hover-shadow { border-radius: 12px; box-shadow: 0 8px 28px alpha(black, 0.35), 0 1px 4px alpha(black, 0.2); }\n\
         .plain-text, .plain-text text { background: none; }\n\
         .page-pill { padding: 2px 10px; border-radius: 999px; }\n\
         .page-spinner { padding: 12px; border-radius: 999px; }\n\
         .continue { padding: 0; min-height: 40px; }\n\
         .continue progressbar > trough { min-width: 0; min-height: 40px; border-radius: 0; \
             background: none; }\n\
         .continue progressbar > trough > progress { min-height: 40px; border-radius: 0; \
             background: color-mix(in srgb, var(--accent-bg-color) 45%, transparent); }\n",
    );
    for (_, class, [r, g, b]) in window::COLORS {
        rules.push_str(&format!(
            ".{class}, .{class}:hover {{ background: rgb({r}, {g}, {b}); }}\n"
        ));
    }
    let css = gtk::CssProvider::new();
    css.load_from_string(&rules);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
