//! Documents that ask for a password: finds out whether one is needed, asks for it in a
//! small dialog, and remembers it until the program ends (never on disk).

use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;

use crate::props::{self, Lock, Passwords};

/// Makes sure `bytes`, the contents of the document at `path`, can be opened, then calls
/// `done` with the same bytes and the password to open it with (`None` for a document that
/// has none). A document
/// whose password is not known yet asks for it; a wrong password says so and asks again.
/// `done` is never called when the dialog is cancelled, so nothing opens.
pub fn unlock(
    parent: &impl IsA<gtk::Widget>,
    passwords: &Passwords,
    path: &Path,
    bytes: Vec<u8>,
    done: impl FnOnce(Vec<u8>, Option<String>) + 'static,
) {
    if !props::maybe_protected(&bytes) {
        return done(bytes, None);
    }
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let known = props::password_for(passwords, path);
    match props::probe(&name, &bytes, known.as_deref()) {
        Lock::Open => done(bytes, known),
        // Not readable at all: the reader says why.
        Lock::Broken(_) => done(bytes, None),
        Lock::Needed | Lock::Wrong => ask(
            parent.upcast_ref(),
            passwords.clone(),
            path.to_path_buf(),
            name,
            Rc::new(bytes),
            known.is_some(),
            Box::new(done),
        ),
    }
}

fn ask(
    parent: &gtk::Widget,
    passwords: Passwords,
    path: std::path::PathBuf,
    name: String,
    bytes: Rc<Vec<u8>>,
    wrong: bool,
    done: Box<dyn FnOnce(Vec<u8>, Option<String>)>,
) {
    let again = parent.clone();
    ask_password(
        parent,
        &name.clone(),
        wrong,
        move |typed| match props::probe(&name, &bytes, Some(&typed)) {
            Lock::Open => {
                props::remember_password(&passwords, &path, &typed);
                done(take(bytes), Some(typed));
            }
            Lock::Broken(_) => done(take(bytes), None),
            Lock::Needed | Lock::Wrong => ask(&again, passwords, path, name, bytes, true, done),
        },
    );
}

/// Asks for the password of the document called `name` (after a `wrong` one: says so) and calls
/// `done` with what was typed. `done` is never called when the dialog is cancelled.
pub fn ask_password(
    parent: &impl IsA<gtk::Widget>,
    name: &str,
    wrong: bool,
    done: impl FnOnce(String) + 'static,
) {
    let text = if wrong {
        format!("That password does not open {name}. Try again.")
    } else {
        format!("{name} is protected. Enter its password to open it.")
    };
    let dialog = adw::AlertDialog::new(Some("Password Required"), Some(&text));
    let entry = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .activates_default(true)
        .placeholder_text("Password")
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Password")]);
    dialog.set_extra_child(Some(&entry));
    dialog.add_responses(&[("cancel", "Cancel"), ("open", "Open")]);
    dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("open"));
    dialog.set_close_response("cancel");
    let focus = entry.clone();
    gtk::glib::idle_add_local_once(move || {
        focus.grab_focus();
    });
    dialog.choose(Some(parent), None::<&gio::Cancellable>, move |response| {
        if response == "open" {
            done(entry.text().to_string());
        }
    });
}

/// The bytes back out of their shared box.
fn take(bytes: Rc<Vec<u8>>) -> Vec<u8> {
    Rc::try_unwrap(bytes).unwrap_or_else(|shared| (*shared).clone())
}
