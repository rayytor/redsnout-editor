//! Links: what the person types as a link's target, and the two dialogs (add or change a link,
//! and the question before a web address is opened). The page view's side is in
//! `pages/links.rs`.

use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use pdfcraft_engine::{LinkAction, LinkZoom};

use crate::pages::PageView;

/// The link meant by `typed`: a web or email address, or a page of this document (`Page 3`,
/// or just `3`), which has `pages` pages. The error says what is wrong in plain words.
pub fn parse_target(typed: &str, pages: usize) -> Result<LinkAction, String> {
    let typed = typed.trim();
    let lower = typed.to_lowercase();
    let number = lower.strip_prefix("page").unwrap_or(&lower).trim();
    if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
        return match number.parse::<usize>() {
            Ok(n) if (1..=pages).contains(&n) => Ok(LinkAction::Page {
                page: n - 1,
                zoom: LinkZoom::Inherit,
            }),
            _ => Err(format!("The document's pages are 1 to {pages}")),
        };
    }
    if typed.is_empty() || typed.contains(char::is_whitespace) {
        return Err("Type a web address, or a page such as “Page 3”".into());
    }
    let address = if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
    {
        typed.to_owned()
    } else if typed.contains('@') && !typed.contains(['/', ':']) {
        format!("mailto:{typed}")
    } else if typed.contains('.') && !typed.contains(':') {
        format!("https://{typed}")
    } else {
        return Err("Type a web address, or a page such as “Page 3”".into());
    };
    pdfcraft_engine::links::document_url(&address)
        .map(LinkAction::Uri)
        .map_err(|why| format!("This address can't be used: {why}"))
}

/// A link's target as the dialog shows it, and reads it back.
pub fn target_text(action: &LinkAction) -> String {
    match action {
        LinkAction::Page { page, .. } => format!("Page {}", page + 1),
        LinkAction::Uri(address) => address.clone(),
        LinkAction::Other(_) => String::new(),
    }
}

/// Whether the link box `link` lies over the text box `text` (both `[x0, y0, x1, y1]` in the
/// same coordinates): they share some width and at least half the height of the lower one, so
/// that the line above or below, whose boxes touch, does not count.
pub fn covers(link: [f64; 4], text: [f64; 4]) -> bool {
    let across = link[2].min(text[2]) - link[0].max(text[0]);
    let down = link[3].min(text[3]) - link[1].max(text[1]);
    let lower = (link[3] - link[1]).min(text[3] - text[1]);
    across > 0.5 && down > lower / 2.0
}

/// Ctrl+K and the "Insert link" button: the target of the selected text, typed.
pub fn show_dialog(window: &adw::ApplicationWindow, view: &Rc<PageView>) {
    let current = match view.selection_link() {
        Ok(current) => current,
        Err(why) => {
            view.notify(&why);
            return;
        }
    };
    let pages = view.page_count();
    let linked = current.is_some();
    let heading = if linked { "Edit Link" } else { "Insert Link" };
    let dialog = adw::AlertDialog::new(
        Some(heading),
        Some("A web address, or a page of this document, such as “Page 3”."),
    );
    let entry = gtk::Entry::builder()
        .placeholder_text("Web address or page")
        .text(current.as_ref().map(target_text).unwrap_or_default())
        .activates_default(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Link target")]);
    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", "Cancel");
    if linked {
        dialog.add_response("remove", "Remove Link");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    }
    dialog.add_response("apply", "Apply");
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("apply"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("apply", parse_target(&entry.text(), pages).is_ok());
    let weak = dialog.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(dialog) = weak.upgrade() {
            dialog.set_response_enabled("apply", parse_target(&entry.text(), pages).is_ok());
        }
    });
    let view = view.clone();
    let typed = entry.clone();
    dialog.connect_response(None, move |_, response| {
        match response {
            "apply" => {
                if let Ok(action) = parse_target(&typed.text(), pages) {
                    view.set_link(Some(action));
                }
            }
            "remove" => view.set_link(None),
            _ => {}
        }
        view.focus_editor();
    });
    dialog.present(Some(window));
    entry.grab_focus();
}

/// Shows where a web link of the document goes, and opens it only when the person says so.
pub fn ask_to_open(parent: &impl IsA<gtk::Widget>, address: String) {
    let dialog = adw::AlertDialog::new(Some("Open Link?"), Some(&address));
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("open", "Open");
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let window = parent.root().and_downcast::<gtk::Window>();
    dialog.connect_response(Some("open"), move |_, _| {
        gtk::UriLauncher::new(&address).launch(window.as_ref(), gio::Cancellable::NONE, |result| {
            if let Err(e) = result {
                eprintln!("redsnout-editor: the link could not be opened: {e}");
            }
        });
    });
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(n: usize) -> LinkAction {
        LinkAction::Page {
            page: n,
            zoom: LinkZoom::Inherit,
        }
    }

    #[test]
    fn a_typed_target_is_a_page_or_an_address() {
        assert_eq!(parse_target("Page 3", 5), Ok(page(2)));
        assert_eq!(parse_target(" page3 ", 5), Ok(page(2)));
        assert_eq!(parse_target("5", 5), Ok(page(4)));
        assert!(parse_target("page 6", 5).is_err());
        assert!(parse_target("0", 5).is_err());
        let uri = |typed| parse_target(typed, 5);
        assert_eq!(
            uri("example.org/a"),
            Ok(LinkAction::Uri("https://example.org/a".into()))
        );
        assert_eq!(
            uri("http://example.org"),
            Ok(LinkAction::Uri("http://example.org".into()))
        );
        assert_eq!(
            uri("a@example.org"),
            Ok(LinkAction::Uri("mailto:a@example.org".into()))
        );
        for bad in [
            "",
            "hello",
            "two words",
            "file:///etc/passwd",
            "javascript:x",
        ] {
            assert!(uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_link_on_the_next_line_does_not_cover_the_text() {
        let text = [10.0, 100.0, 50.0, 112.0];
        assert!(covers(text, text));
        assert!(covers([45.0, 101.0, 90.0, 113.0], text));
        assert!(
            !covers([10.0, 111.0, 50.0, 123.0], text),
            "the line beside it"
        );
        assert!(
            !covers([50.0, 100.0, 90.0, 112.0], text),
            "right after the text"
        );
    }
}
