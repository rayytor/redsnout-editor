//! Editing the properties of several documents at once.
//!
//! The dialog asks for the author, subject, keywords and publication date (written into every
//! PDF, through `props::save`) and for tags and collections (kept in Redsnout Editor's settings). A
//! field left empty changes nothing. The PDFs are written one after the other on a background
//! thread, so the window stays alive; a document that cannot be written (locked, read-only,
//! missing) is skipped and named in the summary, and the others are still changed.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use crate::props::{self, Changes};
use crate::settings::{self, Settings};

/// A document to change, and the password this run knows for it.
pub struct Target {
    pub path: PathBuf,
    pub password: Option<String>,
}

/// What came of it.
pub struct Report {
    /// The documents that were changed.
    pub changed: Vec<PathBuf>,
}

/// Why a document was not changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    Locked,
    ReadOnly,
    Missing,
    /// Open in the reader.
    InUse,
    Failed(String),
}

impl Skip {
    fn label(&self) -> String {
        match self {
            Skip::Locked => "locked".to_string(),
            Skip::ReadOnly => "read-only".to_string(),
            Skip::Missing => "file not found".to_string(),
            Skip::InUse => "open in the reader".to_string(),
            Skip::Failed(e) => e.clone(),
        }
    }
}

/// What the dialog asks for. An empty field is `None` or an empty list: leave as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub date: Option<props::Date>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
    pub add_collections: Vec<String>,
}

impl Request {
    /// The changes to every PDF: only the fields that were filled in.
    pub fn pdf_changes(&self) -> Changes {
        let mut changes = Changes::default();
        let mut put = |key: &'static str, value: Option<&String>| {
            if let Some(v) = value {
                changes.info.push((key, v.clone()));
            }
        };
        put("Author", self.author.as_ref());
        put("Subject", self.subject.as_ref());
        put("Keywords", self.keywords.as_ref());
        if let Some(date) = self.date {
            changes.info.push(("CreationDate", props::pdf_date(date)));
        }
        changes
    }

    /// Whether the dialog asks for anything at all.
    pub fn is_empty(&self) -> bool {
        self.pdf_changes().is_empty() && !self.has_app_changes()
    }

    /// Whether tags or collections change (these live in Redsnout Editor's settings, not in the PDF).
    pub fn has_app_changes(&self) -> bool {
        !self.add_tags.is_empty()
            || !self.remove_tags.is_empty()
            || !self.add_collections.is_empty()
    }
}

/// The tags of a document after `remove` went and `add` came (letter case ignored when
/// matching; what is there keeps its order).
pub fn change_tags(tags: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let mut result: Vec<String> = tags
        .iter()
        .filter(|t| !remove.iter().any(|r| r.to_lowercase() == t.to_lowercase()))
        .cloned()
        .collect();
    for tag in add {
        props::add_tags(&mut result, tag);
    }
    result
}

/// The one-line title and the longer text of the summary at the end.
pub fn summary(total: usize, changed: usize, skipped: &[(String, Skip)]) -> (String, String) {
    let title = if skipped.is_empty() {
        match total {
            1 => "Changed the document".to_string(),
            n => format!("Changed {n} documents"),
        }
    } else {
        format!("Changed {changed} of {total} documents")
    };
    let text = if skipped.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = skipped
            .iter()
            .map(|(name, why)| format!("{name} ({})", why.label()))
            .collect();
        format!("Skipped: {}", list.join(", "))
    };
    (title, text)
}

/// Looks at a document before writing it: can its PDF fields be changed?
fn check(target: &Target) -> Result<(), Skip> {
    let path = &target.path;
    let Ok(meta) = std::fs::metadata(path) else {
        return Err(Skip::Missing);
    };
    if !meta.is_file() {
        return Err(Skip::Missing);
    }
    if meta.permissions().readonly() {
        return Err(Skip::ReadOnly);
    }
    let bytes = std::fs::read(path).map_err(|e| Skip::Failed(e.to_string()))?;
    if props::maybe_protected(&bytes) {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match props::probe(&name, &bytes, target.password.as_deref()) {
            props::Lock::Open => {}
            props::Lock::Needed | props::Lock::Wrong => return Err(Skip::Locked),
            props::Lock::Broken(e) => return Err(Skip::Failed(e)),
        }
    }
    Ok(())
}

/// Writes the changes into one PDF.
fn write(target: &Target, changes: &Changes) -> Result<(), Skip> {
    check(target)?;
    props::save(&target.path, target.password.as_deref(), changes).map_err(Skip::Failed)
}

/// The names of the documents as listed in the summary: the file name.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

type Item = (usize, Result<(), Skip>);

struct Dialog {
    dialog: adw::Dialog,
    stack: gtk::Stack,
    cancel: gtk::Button,
    apply: gtk::Button,
    author: adw::EntryRow,
    subject: adw::EntryRow,
    keywords: adw::EntryRow,
    /// The buttons that take the author, subject or keywords out of the documents.
    clear_author: gtk::ToggleButton,
    clear_subject: gtk::ToggleButton,
    clear_keywords: gtk::ToggleButton,
    date: adw::EntryRow,
    date_group: adw::PreferencesGroup,
    add_tags: adw::EntryRow,
    remove_tags: adw::EntryRow,
    new_collection: adw::EntryRow,
    collection_checks: Vec<(String, gtk::CheckButton)>,
    progress_bar: gtk::ProgressBar,
    progress_text: gtk::Label,
    done_page: adw::StatusPage,
    started: Cell<bool>,
}

/// The picture of the summary when every document was changed: a tick. (`emblem-ok-symbolic`
/// is not among GNOME's icons, and GTK drew its missing-picture sign in its place.)
const DONE_ICON: &str = "object-select-symbolic";

/// A button at the end of `row` that takes its field out of the documents: while it is on,
/// the row is emptied and can't be typed into.
fn clear_button(row: &adw::EntryRow, label: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::builder()
        .icon_name("edit-clear-symbolic")
        .tooltip_text(label)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    let r = row.clone();
    button.connect_toggled(move |b| {
        if b.is_active() {
            r.set_text("");
        }
        r.set_editable(!b.is_active());
    });
    row.add_suffix(&button);
    button
}

const DATE_HINT: &str = "Publication date: 2019, 2019-05 or 2019-05-17.";

impl Dialog {
    /// What was typed, or what is wrong with it.
    fn request(&self) -> Result<Request, String> {
        let line = |row: &adw::EntryRow| {
            let text = row.text().split_whitespace().collect::<Vec<_>>().join(" ");
            (!text.is_empty()).then_some(text)
        };
        let list = |row: &adw::EntryRow| {
            let mut tags = Vec::new();
            props::add_tags(&mut tags, row.text().as_str());
            tags
        };
        let keywords = props::tidy_list(self.keywords.text().as_str());
        let author = props::tidy_list(self.author.text().as_str());
        let date_text = self.date.text();
        let date = if date_text.trim().is_empty() {
            None
        } else {
            Some(props::parse_date(&date_text)?)
        };
        let mut add_collections: Vec<String> = self
            .collection_checks
            .iter()
            .filter(|(_, check)| check.is_active())
            .map(|(name, _)| name.clone())
            .collect();
        if let Some(new) = settings::tidy_collection_name(self.new_collection.text().as_str())
            && !add_collections
                .iter()
                .any(|c| c.to_lowercase() == new.to_lowercase())
        {
            add_collections.push(new);
        }
        // A field whose Remove button is on is written empty, which takes it out.
        let cleared = |button: &gtk::ToggleButton, value: Option<String>| {
            if button.is_active() {
                Some(String::new())
            } else {
                value
            }
        };
        Ok(Request {
            author: cleared(&self.clear_author, (!author.is_empty()).then_some(author)),
            subject: cleared(&self.clear_subject, line(&self.subject)),
            keywords: cleared(
                &self.clear_keywords,
                (!keywords.is_empty()).then_some(keywords),
            ),
            date,
            add_tags: list(&self.add_tags),
            remove_tags: list(&self.remove_tags),
            add_collections,
        })
    }

    /// Enables Apply when something is asked for and nothing typed is wrong.
    fn refresh(&self) {
        if self.started.get() {
            return;
        }
        match self.request() {
            Ok(request) => {
                self.date.remove_css_class("error");
                self.date_group.set_description(Some(DATE_HINT));
                self.apply.set_sensitive(!request.is_empty());
            }
            Err(e) => {
                self.date.add_css_class("error");
                self.date_group.set_description(Some(&e));
                self.apply.set_sensitive(false);
            }
        }
    }
}

/// Opens the dialog for `targets`. `finished` is called once the work is done (the dialog may
/// still be open, showing the summary) with the documents that were changed.
pub fn open(
    parent: &impl IsA<gtk::Widget>,
    targets: Vec<Target>,
    settings: Rc<RefCell<Settings>>,
    busy: Rc<dyn Fn(&Path) -> bool>,
    finished: impl Fn(Report) + 'static,
) {
    if targets.is_empty() {
        return;
    }
    let total = targets.len();
    let title = if total == 1 {
        "Edit Document".to_string()
    } else {
        format!("Edit {total} Documents")
    };

    let entry = |title: &str| {
        adw::EntryRow::builder()
            .title(title)
            .show_apply_button(false)
            .build()
    };
    let author = entry("Author");
    let subject = entry("Subject");
    let keywords = entry("Keywords, separated by commas");
    let from = if total == 1 {
        "From the Document"
    } else {
        "From Each Document"
    };
    let clear_author = clear_button(&author, &format!("Remove the Author {from}"));
    let clear_subject = clear_button(&subject, &format!("Remove the Subject {from}"));
    let clear_keywords = clear_button(&keywords, &format!("Remove the Keywords {from}"));
    let date = entry("Publication date");
    let add_tags = entry("Tags to add, separated by commas");
    let remove_tags = entry("Tags to remove, separated by commas");
    let new_collection = entry("New collection to add to");

    let properties = adw::PreferencesGroup::builder()
        .title("Properties")
        .description(DATE_HINT)
        .build();
    for row in [&author, &subject, &keywords, &date] {
        properties.add(row);
    }
    let hint = adw::PreferencesGroup::builder()
        .description(if total == 1 {
            "A field left empty keeps what the document has now. A field filled in \
             replaces it. The eraser button beside a field takes it out of the document. \
             The title is never changed."
        } else {
            "A field left empty keeps what each document has now. A field filled in \
             replaces it in every document. The eraser button beside a field takes it out \
             of every document. The title is never changed."
        })
        .build();
    let tags = adw::PreferencesGroup::builder().title("Tags").build();
    tags.add(&add_tags);
    tags.add(&remove_tags);
    let collections = adw::PreferencesGroup::builder()
        .title("Add to Collections")
        .build();
    let mut collection_checks = Vec::new();
    for c in settings.borrow().collections() {
        let check = gtk::CheckButton::new();
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&c.name))
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        collections.add(&row);
        collection_checks.push((c.name.clone(), check));
    }
    collections.add(&new_collection);
    let page = adw::PreferencesPage::new();
    page.add(&hint);
    page.add(&properties);
    page.add(&tags);
    page.add(&collections);

    let progress_bar = gtk::ProgressBar::new();
    let progress_text = gtk::Label::builder().css_classes(["dim-label"]).build();
    let progress = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .valign(gtk::Align::Center)
        .margin_start(24)
        .margin_end(24)
        .build();
    progress.append(&progress_bar);
    progress.append(&progress_text);

    let close = gtk::Button::builder()
        .label("Done")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    let done_page = adw::StatusPage::builder()
        .icon_name(DONE_ICON)
        .child(&close)
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&page, Some("form"));
    stack.add_named(&progress, Some("progress"));
    stack.add_named(&done_page, Some("done"));

    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::builder()
        .label("Apply")
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&apply);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&stack));

    let dialog = adw::Dialog::builder()
        .title(&title)
        .content_width(480)
        .content_height(640)
        .child(&view)
        .build();
    let d = Rc::new(Dialog {
        dialog: dialog.clone(),
        stack,
        cancel,
        apply,
        author,
        subject,
        keywords,
        clear_author,
        clear_subject,
        clear_keywords,
        date,
        date_group: properties,
        add_tags,
        remove_tags,
        new_collection,
        collection_checks,
        progress_bar,
        progress_text,
        done_page,
        started: Cell::new(false),
    });
    for row in [
        &d.author,
        &d.subject,
        &d.keywords,
        &d.date,
        &d.add_tags,
        &d.remove_tags,
        &d.new_collection,
    ] {
        let me = Rc::downgrade(&d);
        row.connect_changed(move |_| {
            if let Some(d) = me.upgrade() {
                d.refresh();
            }
        });
    }
    for button in [&d.clear_author, &d.clear_subject, &d.clear_keywords] {
        let me = Rc::downgrade(&d);
        button.connect_toggled(move |_| {
            if let Some(d) = me.upgrade() {
                d.refresh();
            }
        });
    }
    for (_, check) in &d.collection_checks {
        let me = Rc::downgrade(&d);
        check.connect_toggled(move |_| {
            if let Some(d) = me.upgrade() {
                d.refresh();
            }
        });
    }
    let dialog_for_cancel = dialog.clone();
    d.cancel.connect_clicked(move |_| {
        dialog_for_cancel.close();
    });
    let dialog_for_close = dialog.clone();
    close.connect_clicked(move |_| {
        dialog_for_close.close();
    });

    let targets = Rc::new(targets);
    let finished = Rc::new(finished);
    let me = Rc::downgrade(&d);
    d.apply.connect_clicked(move |button| {
        let Some(d) = me.upgrade() else { return };
        if d.started.replace(true) {
            return;
        }
        button.set_sensitive(false);
        let Ok(request) = d.request() else {
            d.started.set(false);
            return;
        };
        run(
            &d,
            request,
            targets.clone(),
            settings.clone(),
            busy.clone(),
            finished.clone(),
        );
    });
    // The dialog's own handlers only hold the form weakly; this keeps it alive until the
    // dialog is closed.
    let keep = RefCell::new(Some(d.clone()));
    dialog.connect_closed(move |_| {
        keep.borrow_mut().take();
    });
    dialog.present(Some(parent));
    d.author.grab_focus();
}

/// Applies `request`: the PDFs on a background thread with a progress bar, then the tags and
/// collections, then the summary.
fn run(
    d: &Rc<Dialog>,
    request: Request,
    targets: Rc<Vec<Target>>,
    settings: Rc<RefCell<Settings>>,
    busy: Rc<dyn Fn(&Path) -> bool>,
    finished: Rc<dyn Fn(Report)>,
) {
    d.dialog.set_can_close(false);
    d.cancel.set_sensitive(false);
    d.stack.set_visible_child_name("progress");
    let total = targets.len();
    d.progress_bar.set_fraction(0.0);
    d.progress_text.set_label(&format!("0 of {total}"));

    let changes = request.pdf_changes();
    // Documents the reader holds are skipped; the thread gets the rest.
    let needs_files = !changes.is_empty();
    let in_use: Vec<bool> = targets
        .iter()
        .map(|t| needs_files && busy(&t.path))
        .collect();
    let (send, receive) = mpsc::channel::<Item>();
    let work: Vec<(usize, PathBuf, Option<String>)> = targets
        .iter()
        .enumerate()
        .filter(|(i, _)| !in_use[*i])
        .map(|(i, t)| (i, t.path.clone(), t.password.clone()))
        .collect();
    if needs_files {
        std::thread::spawn(move || {
            for (i, path, password) in work {
                let target = Target { path, password };
                if send.send((i, write(&target, &changes))).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(send);
    }

    let outcomes: RefCell<Vec<Option<Result<(), Skip>>>> = RefCell::new(
        in_use
            .iter()
            .map(|used| used.then_some(Err(Skip::InUse)))
            .collect(),
    );
    let d = d.clone();
    glib::timeout_add_local(Duration::from_millis(40), move || {
        let mut finished_all = !needs_files;
        if needs_files {
            while let Ok((i, result)) = receive.try_recv() {
                outcomes.borrow_mut()[i] = Some(result);
            }
            let done = outcomes.borrow().iter().filter(|o| o.is_some()).count();
            d.progress_bar.set_fraction(done as f64 / total as f64);
            d.progress_text.set_label(&format!("{done} of {total}"));
            finished_all = done == total;
        }
        if !finished_all {
            return glib::ControlFlow::Continue;
        }
        let results: Vec<Result<(), Skip>> = outcomes
            .borrow()
            .iter()
            .map(|o| o.clone().unwrap_or(Ok(())))
            .collect();
        conclude(&d, &request, &targets, &results, &settings, &finished);
        glib::ControlFlow::Break
    });
}

/// Tags and collections for the documents that were written, the summary, and the report.
fn conclude(
    d: &Dialog,
    request: &Request,
    targets: &[Target],
    results: &[Result<(), Skip>],
    settings: &Rc<RefCell<Settings>>,
    finished: &Rc<dyn Fn(Report)>,
) {
    let changed: Vec<PathBuf> = targets
        .iter()
        .zip(results)
        .filter(|(_, r)| r.is_ok())
        .map(|(t, _)| t.path.clone())
        .collect();
    let skipped: Vec<(String, Skip)> = targets
        .iter()
        .zip(results)
        .filter_map(|(t, r)| r.as_ref().err().map(|e| (file_name(&t.path), e.clone())))
        .collect();
    let mut problem = None;
    if request.has_app_changes() && !changed.is_empty() {
        let mut s = settings.borrow_mut();
        if !request.add_tags.is_empty() || !request.remove_tags.is_empty() {
            for path in &changed {
                let now = s.tags(path);
                let new = change_tags(&now, &request.add_tags, &request.remove_tags);
                if new != now {
                    s.set_tags(path, &new);
                }
            }
        }
        for name in &request.add_collections {
            let name = match s.create_collection(name) {
                Ok(n) => n,
                Err(_) => name.clone(),
            };
            s.add_to_collection(&name, &changed);
        }
        if let Err(e) = s.save() {
            problem = Some(format!("Could not save the library: {e}"));
        }
    }
    let (title, mut text) = summary(targets.len(), changed.len(), &skipped);
    if let Some(p) = problem {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&p);
    }
    d.done_page.set_title(&title);
    d.done_page.set_description(Some(&text));
    d.done_page.set_icon_name(Some(if skipped.is_empty() {
        DONE_ICON
    } else {
        "dialog-warning-symbolic"
    }));
    d.stack.set_visible_child_name("done");
    d.cancel.set_visible(false);
    d.apply.set_visible(false);
    d.dialog.set_can_close(true);
    (finished)(Report { changed });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_filled_fields_go_into_the_pdf() {
        let none = Request::default();
        assert!(none.pdf_changes().is_empty());
        assert!(none.is_empty());
        let r = Request {
            author: Some("Ada".into()),
            date: Some(props::parse_date("2019-05").unwrap()),
            ..Request::default()
        };
        assert_eq!(
            r.pdf_changes().info,
            [
                ("Author", "Ada".to_string()),
                ("CreationDate", "D:201905".to_string())
            ]
        );
        assert!(!r.is_empty());
        // Tags and collections alone do not touch the PDF.
        let t = Request {
            add_tags: vec!["x".into()],
            ..Request::default()
        };
        assert!(t.pdf_changes().is_empty());
        assert!(!t.is_empty());
        assert!(t.has_app_changes());
    }

    #[test]
    fn tags_are_removed_then_added_without_repeats() {
        let have = vec!["Tax".to_string(), "2024".to_string(), "Old".to_string()];
        let new = change_tags(
            &have,
            &["old".to_string(), "Urgent".to_string(), "TAX".to_string()],
            &["OLD".to_string(), "missing".to_string()],
        );
        // "Old" is removed first, so the added "old" comes back at the end.
        assert_eq!(new, ["Tax", "2024", "old", "Urgent"]);
        assert_eq!(change_tags(&have, &[], &[]), have);
    }

    #[test]
    fn the_summary_names_what_was_skipped() {
        assert_eq!(summary(1, 1, &[]).0, "Changed the document");
        assert_eq!(
            summary(8, 8, &[]),
            ("Changed 8 documents".into(), "".into())
        );
        let skipped = vec![
            ("x.pdf".to_string(), Skip::Locked),
            ("y.pdf".to_string(), Skip::ReadOnly),
        ];
        assert_eq!(
            summary(8, 6, &skipped),
            (
                "Changed 6 of 8 documents".to_string(),
                "Skipped: x.pdf (locked), y.pdf (read-only)".to_string()
            )
        );
    }

    #[test]
    fn missing_and_read_only_files_are_recognised() {
        let folder = std::env::temp_dir().join("redsnout-editor-batch-check");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let target = |name: &str| Target {
            path: folder.join(name),
            password: None,
        };
        assert_eq!(check(&target("nothing.pdf")), Err(Skip::Missing));
        std::fs::write(folder.join("ro.pdf"), b"%PDF-1.4").unwrap();
        let mut perms = std::fs::metadata(folder.join("ro.pdf"))
            .unwrap()
            .permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(folder.join("ro.pdf"), perms).unwrap();
        assert_eq!(check(&target("ro.pdf")), Err(Skip::ReadOnly));
    }
}
