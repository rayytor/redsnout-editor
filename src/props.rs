//! What the library can change about a document: the properties that live in the PDF (title,
//! author, subject, keywords, publication date, bookmarks, the password to open it) and the
//! plain text rules around them (dates, comma lists, tags).
//!
//! The PDF is read and written by the engine only. `save` applies one batch of changes to a
//! file and writes it back through a temporary file, so a failed write never damages it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pdfcraft_engine::{Edit, Protection, Session};
use pdfcraft_render::{OpenError, OutlineItem};

/// The passwords typed in during this run, by document. They are never written anywhere.
pub type Passwords = Rc<RefCell<HashMap<PathBuf, String>>>;

/// The password typed in for a document during this run, if any.
pub fn password_for(passwords: &Passwords, path: &Path) -> Option<String> {
    passwords.borrow().get(&key(path)).cloned()
}

/// Remembers a password that opened a document, until the program ends.
pub fn remember_password(passwords: &Passwords, path: &Path, password: &str) {
    passwords
        .borrow_mut()
        .insert(key(path), password.to_string());
}

/// Forgets the password of a document (it has none any more).
pub fn forget_password(passwords: &Passwords, path: &Path) {
    passwords.borrow_mut().remove(&key(path));
}

fn key(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

// ---- Dates ----

/// A publication date: a year, a year and month, or a whole day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    pub year: u16,
    pub month: Option<u8>,
    pub day: Option<u8>,
}

fn days_in(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        _ => 28,
    }
}

/// A date typed by the user: "2019", "2019-05" or "2019-05-17". The error says what is wrong.
pub fn parse_date(text: &str) -> Result<Date, String> {
    let text = text.trim();
    let parts: Vec<&str> = text.split('-').collect();
    let number = |part: &str, digits: usize, what: &str| -> Result<u16, String> {
        if part.len() != digits || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("The {what} needs {digits} digits."));
        }
        part.parse()
            .map_err(|_| format!("The {what} is not a number."))
    };
    let year = number(parts[0], 4, "year")?;
    if year < 1000 {
        return Err("The year must be 1000 or later.".to_string());
    }
    let month = match parts.get(1) {
        Some(m) => {
            let m = number(m, 2, "month")? as u8;
            if !(1..=12).contains(&m) {
                return Err("The month must be between 01 and 12.".to_string());
            }
            Some(m)
        }
        None => None,
    };
    let day = match parts.get(2) {
        Some(d) => {
            let d = number(d, 2, "day")? as u8;
            if d == 0 || d > days_in(year, month.unwrap_or(1)) {
                return Err("That day does not exist in that month.".to_string());
            }
            Some(d)
        }
        None => None,
    };
    if parts.len() > 3 {
        return Err("Use a year, 2019-05 or 2019-05-17.".to_string());
    }
    Ok(Date { year, month, day })
}

/// The date as the user sees and types it: "2019", "2019-05", "2019-05-17".
pub fn show_date(date: Date) -> String {
    match (date.month, date.day) {
        (Some(m), Some(d)) => format!("{:04}-{m:02}-{d:02}", date.year),
        (Some(m), None) => format!("{:04}-{m:02}", date.year),
        _ => format!("{:04}", date.year),
    }
}

/// The date as a PDF date string: "D:2019", "D:201905", "D:20190517" (the PDF standard allows
/// the missing parts to be left off).
pub fn pdf_date(date: Date) -> String {
    match (date.month, date.day) {
        (Some(m), Some(d)) => format!("D:{:04}{m:02}{d:02}", date.year),
        (Some(m), None) => format!("D:{:04}{m:02}", date.year),
        _ => format!("D:{:04}", date.year),
    }
}

/// The date in a PDF date string such as "D:20190517123000+02'00'". Anything after the day
/// is dropped; text that is no date gives `None`.
pub fn read_pdf_date(raw: &str) -> Option<Date> {
    let digits: String = raw
        .trim()
        .trim_start_matches("D:")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.len() < 4 {
        return None;
    }
    let year: u16 = digits[..4].parse().ok()?;
    let month = digits.get(4..6).and_then(|m| m.parse::<u8>().ok());
    let day = digits.get(6..8).and_then(|d| d.parse::<u8>().ok());
    let month = month.filter(|m| (1..=12).contains(m));
    let day = month
        .and(day)
        .filter(|d| *d >= 1 && *d <= days_in(year, month.unwrap_or(1)));
    (year > 0).then_some(Date { year, month, day })
}

// ---- Lists and tags ----

/// Words separated by commas as one tidy line: "A,  B ,,C" becomes "A, B, C".
pub fn tidy_list(text: &str) -> String {
    text.split(',')
        .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The longest a tag may be.
pub const TAG_LENGTH: usize = 40;

/// One tag from what was typed: spaces tidied, cut to [`TAG_LENGTH`] letters; `None` if
/// nothing is left.
pub fn tidy_tag(text: &str) -> Option<String> {
    let tag: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(TAG_LENGTH)
        .collect();
    let tag = tag.trim().to_string();
    (!tag.is_empty()).then_some(tag)
}

/// Adds the tags typed in `text` (separated by commas) to `tags`. A tag that is there already
/// (whatever its letter case) is not added twice. Returns whether anything was added.
pub fn add_tags(tags: &mut Vec<String>, text: &str) -> bool {
    let mut added = false;
    for tag in text.split(',').filter_map(tidy_tag) {
        if !tags.iter().any(|t| t.to_lowercase() == tag.to_lowercase()) {
            tags.push(tag);
            added = true;
        }
    }
    added
}

// ---- What the PDF has ----

/// One bookmark of the outline, in reading order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    /// Where it is: the index among the top-level bookmarks, then among its children...
    pub path: Vec<usize>,
    pub title: String,
    /// The page it goes to, counted from 0.
    pub page: Option<usize>,
}

/// The outline as one list, parents before their children.
pub fn flatten(outline: &[OutlineItem]) -> Vec<Bookmark> {
    fn walk(items: &[OutlineItem], path: &mut Vec<usize>, out: &mut Vec<Bookmark>) {
        for (i, item) in items.iter().enumerate() {
            path.push(i);
            out.push(Bookmark {
                path: path.clone(),
                title: item.title.clone(),
                page: item.page,
            });
            walk(&item.children, path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(outline, &mut Vec::new(), &mut out);
    out
}

/// What the engine knows about a file, as the library shows and edits it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Properties {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    /// The date as the PDF has it (CreationDate), cut down to what the library shows.
    pub date: Option<Date>,
    /// 0 until the engine has opened the document.
    pub pages: usize,
    pub bookmarks: Vec<Bookmark>,
    /// The file asks for a password to open.
    pub protected: bool,
}

/// A property as one tidy line: runs of spaces and line breaks become one space.
pub fn clean(text: &Option<String>) -> Option<String> {
    text.as_deref()
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty())
}

/// Reads the properties of the open document `id`.
pub fn read(session: &Session, id: pdfcraft_engine::DocId) -> Option<Properties> {
    let doc = session.get(id)?;
    let info = &doc.info;
    Some(Properties {
        title: clean(&info.title),
        author: clean(&info.author),
        // The subject keeps its line breaks (it is edited in a box of several lines).
        subject: info
            .subject
            .as_deref()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
        keywords: clean(&info.keywords),
        date: doc
            .info_value("CreationDate")
            .as_deref()
            .and_then(read_pdf_date),
        pages: info.pages.len(),
        bookmarks: flatten(&info.outline),
        protected: info.encrypted,
    })
}

/// Whether the file has a password to open. The answer comes from the engine; a file that is
/// not protected opens with no password at all.
#[derive(Debug, PartialEq, Eq)]
pub enum Lock {
    Open,
    /// A password is needed (none was given).
    Needed,
    /// The password given does not fit.
    Wrong,
    /// Not a readable PDF.
    Broken(String),
}

/// Whether `bytes` could hold an encryption dictionary. A cheap look at the bytes so that the
/// large majority of files, which have none, are not opened twice just to find out.
pub fn maybe_protected(bytes: &[u8]) -> bool {
    bytes.windows(8).any(|w| w == b"/Encrypt")
}

/// Asks the engine whether `bytes` open with `password`.
pub fn probe(name: &str, bytes: &[u8], password: Option<&str>) -> Lock {
    let mut session = Session::new();
    match session.open(name, None, Arc::new(bytes.to_vec()), password) {
        Ok(_) => Lock::Open,
        Err(OpenError::NeedsPassword) => Lock::Needed,
        Err(OpenError::WrongPassword) => Lock::Wrong,
        Err(e) => Lock::Broken(e.to_string()),
    }
}

// ---- Changing the file ----

/// What happens to the password to open the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PasswordChange {
    #[default]
    Keep,
    Set(String),
    Remove,
}

/// Everything one Save changes in the PDF. Bookmarks are named by their `path` in the outline
/// as it was when the card was opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    /// (key, value) for the entries of the document information that changed; an empty value
    /// clears the entry.
    pub info: Vec<(&'static str, String)>,
    pub renames: Vec<(Vec<usize>, String)>,
    pub deletes: Vec<Vec<usize>>,
    /// New top-level bookmarks: title and page (from 0), in order.
    pub adds: Vec<(String, usize)>,
    pub password: PasswordChange,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.info.is_empty()
            && self.renames.is_empty()
            && self.deletes.is_empty()
            && self.adds.is_empty()
            && self.password == PasswordChange::Keep
    }
}

/// The engine's edits for `changes`, in the order that keeps every bookmark path true: renames
/// first (they move nothing), then deletions from the back of the outline to the front, then
/// the new bookmarks at the end of the top level. `top` is how many top-level bookmarks the
/// outline has now.
pub fn edits_for(changes: &Changes, top: usize) -> Vec<Edit> {
    let mut edits = Vec::new();
    for (key, value) in &changes.info {
        edits.push(Edit::SetInfo {
            key: (*key).to_string(),
            value: value.clone(),
        });
    }
    for (path, title) in &changes.renames {
        edits.push(Edit::RenameBookmark {
            path: path.clone(),
            title: title.clone(),
        });
    }
    let mut deletes = changes.deletes.clone();
    deletes.sort();
    deletes.dedup();
    // A bookmark under a deleted one goes with it.
    let kept: Vec<Vec<usize>> = deletes
        .iter()
        .filter(|p| {
            !deletes
                .iter()
                .any(|q| q.len() < p.len() && p.starts_with(q))
        })
        .cloned()
        .collect();
    let top_deleted = kept.iter().filter(|p| p.len() == 1).count();
    for path in kept.iter().rev() {
        edits.push(Edit::DeleteBookmark { path: path.clone() });
    }
    let first = top.saturating_sub(top_deleted);
    for (at, (title, page)) in (first..).zip(&changes.adds) {
        edits.push(Edit::AddBookmark {
            parent: Vec::new(),
            index: at,
            title: title.clone(),
            page: *page,
            left: None,
            top: None,
        });
    }
    match &changes.password {
        PasswordChange::Keep => {}
        PasswordChange::Set(password) => edits.push(Edit::Protect(Protection {
            open_password: Some(password.clone()),
            ..Protection::default()
        })),
        PasswordChange::Remove => edits.push(Edit::RemoveProtection),
    }
    edits
}

/// The file that writing to `path` changes: symbolic links are followed (also one to a file
/// that is not there), so that the file a link points to is saved and the link stays a link.
fn write_target(path: &Path) -> Result<PathBuf, String> {
    let mut target = path.to_path_buf();
    // As many links as the system itself follows.
    for _ in 0..40 {
        let Ok(to) = std::fs::read_link(&target) else {
            return Ok(target);
        };
        // A link's own path is read from the folder the link is in.
        target = match target.parent() {
            Some(folder) => folder.join(to),
            None => to,
        };
    }
    Err(format!("{}: too many symbolic links", path.display()))
}

/// Writes `bytes` over `path` through a temporary file next to it, renamed into place, so a
/// failed write never leaves half a file behind. A read-only file is left as it is. The file
/// keeps its permissions: who may read and change it (a private file became one for everybody).
pub fn write_through_temporary(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let target = write_target(path)?;
    // Renaming over a read-only file works, so it has to be asked.
    let permissions = std::fs::metadata(&target).ok().map(|m| m.permissions());
    if permissions.as_ref().is_some_and(|p| p.readonly()) {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        return Err(format!("Nothing was saved: {name} is read-only"));
    }
    let mut temporary = target.as_os_str().to_owned();
    temporary.push(".redsnout-editor-saving");
    if let Err(e) = write_with(Path::new(&temporary), bytes, permissions)
        .and_then(|()| std::fs::rename(&temporary, &target))
    {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Writes a new file at `path`, with these permissions if given. The file has them before the
/// first byte is in it, so that what is private is never readable by others, not for a moment.
fn write_with(
    path: &Path,
    bytes: &[u8],
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if permissions.is_some() {
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Some(permissions) = permissions {
        // Some places know no permissions (a USB stick, a network folder): saving goes first.
        let _ = file.set_permissions(permissions);
    }
    file.write_all(bytes)
}

/// Applies `changes` to the file at `path` (opened with `password` if it has one) and writes
/// it back. Nothing is written when any change fails. Meant for a background thread.
pub fn save(path: &Path, password: Option<&str>, changes: &Changes) -> Result<(), String> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
        return Err(format!("{name} is read-only"));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut session = Session::new();
    let id = session
        .open(
            &name,
            Some(path.to_string_lossy().into_owned()),
            Arc::new(bytes),
            password,
        )
        .map_err(|e| e.to_string())?;
    let top = session.get(id).map_or(0, |d| d.info.outline.len());
    for edit in edits_for(changes, top) {
        session.apply(id, edit).map_err(|e| e.to_string())?;
    }
    let out = session.save_bytes(id).map_err(|e| e.to_string())?;
    session.check_save(id, &out).map_err(|e| e.to_string())?;
    write_through_temporary(path, out.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_through_a_link_writes_the_file_it_points_to_and_keeps_the_link() {
        use std::os::unix::fs::symlink;
        let folder =
            std::env::temp_dir().join(format!("redsnout-editor-link-{}", std::process::id()));
        let inner = folder.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("real.pdf"), b"old").unwrap();
        // A relative link, a link to that link, a linked folder and a link to nothing.
        symlink("inner/real.pdf", folder.join("link.pdf")).unwrap();
        symlink(folder.join("link.pdf"), folder.join("chain.pdf")).unwrap();
        symlink("inner", folder.join("linked")).unwrap();
        symlink("inner/later.pdf", folder.join("dangling.pdf")).unwrap();
        let through = [
            ("link.pdf", "real.pdf"),
            ("chain.pdf", "real.pdf"),
            ("linked/real.pdf", "real.pdf"),
            ("dangling.pdf", "later.pdf"),
        ];
        for (path, real) in through {
            write_through_temporary(&folder.join(path), path.as_bytes()).unwrap();
            assert_eq!(std::fs::read(inner.join(real)).unwrap(), path.as_bytes());
        }
        for link in ["link.pdf", "chain.pdf", "linked", "dangling.pdf"] {
            assert!(folder.join(link).is_symlink(), "{link}");
        }

        let mut permissions = std::fs::metadata(inner.join("real.pdf"))
            .unwrap()
            .permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(inner.join("real.pdf"), permissions).unwrap();
        for path in ["link.pdf", "inner/real.pdf"] {
            let error = write_through_temporary(&folder.join(path), b"new").unwrap_err();
            assert!(error.contains("read-only"), "{error}");
        }
        assert_eq!(
            std::fs::read(inner.join("real.pdf")).unwrap(),
            b"linked/real.pdf"
        );
        assert!(folder.join("link.pdf").is_symlink());

        symlink("loop.pdf", folder.join("loop.pdf")).unwrap();
        assert!(write_through_temporary(&folder.join("loop.pdf"), b"new").is_err());
        assert_eq!(std::fs::read_dir(&inner).unwrap().count(), 2);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn saving_keeps_the_files_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let folder =
            std::env::temp_dir().join(format!("redsnout-editor-mode-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("private.pdf");
        for mode in [0o600, 0o640, 0o644, 0o666] {
            std::fs::write(&path, b"old").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            write_through_temporary(&path, b"new").unwrap();
            let now = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(now, mode, "{now:o} instead of {mode:o}");
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
        }
        // A new file is like any other the user makes.
        std::fs::write(folder.join("plain"), b"").unwrap();
        write_through_temporary(&folder.join("new.pdf"), b"new").unwrap();
        let mode = |name: &str| {
            let meta = std::fs::metadata(folder.join(name)).unwrap();
            meta.permissions().mode()
        };
        assert_eq!(mode("new.pdf"), mode("plain"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn date(y: u16, m: Option<u8>, d: Option<u8>) -> Date {
        Date {
            year: y,
            month: m,
            day: d,
        }
    }

    #[test]
    fn dates_are_a_year_a_month_or_a_day() {
        assert_eq!(parse_date("2019"), Ok(date(2019, None, None)));
        assert_eq!(parse_date(" 2019-05 "), Ok(date(2019, Some(5), None)));
        assert_eq!(parse_date("2019-05-17"), Ok(date(2019, Some(5), Some(17))));
        assert_eq!(parse_date("2024-02-29"), Ok(date(2024, Some(2), Some(29))));
    }

    #[test]
    fn nonsense_dates_are_refused_with_a_reason() {
        for bad in [
            "",
            "abc",
            "19",
            "2019-13",
            "2019-00",
            "2019-02-29",
            "2019-04-31",
            "2019-05-00",
            "2019-5-17",
            "2019-05-17-01",
            "0999",
            "2019/05/17",
            "20190517",
            "-2019",
        ] {
            assert!(parse_date(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(parse_date("1900-02-29").is_err(), "1900 is no leap year");
        assert!(parse_date("2000-02-29").is_ok());
    }

    #[test]
    fn dates_go_to_the_pdf_and_come_back() {
        for text in ["2019", "2019-05", "2019-05-17"] {
            let d = parse_date(text).unwrap();
            assert_eq!(show_date(d), text);
            assert_eq!(read_pdf_date(&pdf_date(d)), Some(d), "{text}");
        }
        assert_eq!(pdf_date(date(2019, Some(5), Some(17))), "D:20190517");
        assert_eq!(pdf_date(date(2019, Some(5), None)), "D:201905");
        assert_eq!(pdf_date(date(2019, None, None)), "D:2019");
    }

    #[test]
    fn a_full_pdf_timestamp_shows_its_day() {
        assert_eq!(
            read_pdf_date("D:20190517123000+02'00'"),
            Some(date(2019, Some(5), Some(17)))
        );
        assert_eq!(read_pdf_date("D:2019"), Some(date(2019, None, None)));
        assert_eq!(
            read_pdf_date("20190517"),
            Some(date(2019, Some(5), Some(17)))
        );
        // A broken month drops the rest rather than inventing a date.
        assert_eq!(read_pdf_date("D:20191317"), Some(date(2019, None, None)));
        assert_eq!(read_pdf_date("D:abcd"), None);
        assert_eq!(read_pdf_date(""), None);
    }

    #[test]
    fn lists_are_tidied() {
        assert_eq!(tidy_list("  A  Smith ,, B Jones ,"), "A Smith, B Jones");
        assert_eq!(tidy_list(" , "), "");
    }

    #[test]
    fn tags_are_split_tidied_and_never_repeated() {
        let mut tags = vec!["Work".to_string()];
        assert!(add_tags(&mut tags, "sci-fi,  To  Read , work, ,Receipts"));
        assert_eq!(tags, ["Work", "sci-fi", "To Read", "Receipts"]);
        assert!(!add_tags(&mut tags, "WORK, ,"));
        assert!(!add_tags(&mut tags, ""));
        let long = "x".repeat(100);
        assert_eq!(tidy_tag(&long).unwrap().chars().count(), TAG_LENGTH);
        assert_eq!(tidy_tag("   "), None);
    }

    #[test]
    fn the_outline_is_listed_parents_first_with_paths() {
        let item = |title: &str, children: Vec<OutlineItem>| OutlineItem {
            title: title.to_string(),
            page: Some(3),
            view: pdfcraft_render::DestView::Top,
            action: None,
            children,
            open: true,
            color: None,
            italic: false,
            bold: false,
        };
        let outline = vec![
            item("A", vec![item("A1", vec![]), item("A2", vec![])]),
            item("B", vec![]),
        ];
        let flat = flatten(&outline);
        let got: Vec<(&str, &[usize])> = flat
            .iter()
            .map(|b| (b.title.as_str(), b.path.as_slice()))
            .collect();
        assert_eq!(
            got,
            [
                ("A", &[0][..]),
                ("A1", &[0, 0][..]),
                ("A2", &[0, 1][..]),
                ("B", &[1][..])
            ]
        );
    }

    #[test]
    fn bookmark_edits_keep_their_paths_true() {
        let changes = Changes {
            renames: vec![(vec![1], "Two".into())],
            deletes: vec![vec![0], vec![2, 1], vec![2], vec![0, 3]],
            adds: vec![("New".into(), 4), ("Newer".into(), 5)],
            ..Changes::default()
        };
        let edits = edits_for(&changes, 3);
        let kinds: Vec<String> = edits
            .iter()
            .map(|e| match e {
                Edit::RenameBookmark { path, .. } => format!("rename {path:?}"),
                Edit::DeleteBookmark { path } => format!("delete {path:?}"),
                Edit::AddBookmark { index, title, .. } => format!("add {title} at {index}"),
                _ => "other".into(),
            })
            .collect();
        // [2,1] and [0,3] go with their parents; later siblings are deleted first; the new
        // bookmarks follow the 3 - 2 = 1 top-level bookmarks left.
        assert_eq!(
            kinds,
            [
                "rename [1]",
                "delete [2]",
                "delete [0]",
                "add New at 1",
                "add Newer at 2"
            ]
        );
    }

    #[test]
    fn no_changes_means_no_edits() {
        assert!(Changes::default().is_empty());
        assert!(edits_for(&Changes::default(), 5).is_empty());
        let c = Changes {
            password: PasswordChange::Remove,
            ..Changes::default()
        };
        assert!(!c.is_empty());
    }

    // ---- With the real engine, on a sample PDF and copies of the test PDFs ----

    fn copies_of(test: &str, name: &str) -> Vec<PathBuf> {
        let folder = std::env::temp_dir().join(format!("redsnout-editor-props-{test}-{name}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let write = |(i, bytes)| {
            let to = folder.join(format!("{i}.pdf"));
            std::fs::write(&to, bytes).unwrap();
            to
        };
        crate::testpdf::sources(name)
            .into_iter()
            .enumerate()
            .map(write)
            .collect()
    }

    fn open(path: &Path, password: Option<&str>) -> (Session, pdfcraft_engine::DocId) {
        let mut session = Session::new();
        let id = session
            .open(
                "t.pdf",
                None,
                Arc::new(std::fs::read(path).unwrap()),
                password,
            )
            .unwrap();
        (session, id)
    }

    #[test]
    fn info_and_date_are_written_and_read_back() {
        for path in copies_of("t1", "09_finance_berkshire_2022_letter.pdf") {
            let changes = Changes {
                info: vec![
                    ("Title", "A New Title".into()),
                    ("Author", "Ann Lee, Bo Chen".into()),
                    ("Subject", "Line one\nLine two".into()),
                    ("Keywords", "money, letters".into()),
                    ("CreationDate", pdf_date(parse_date("2019-05-17").unwrap())),
                ],
                ..Changes::default()
            };
            save(&path, None, &changes).unwrap();
            let (session, id) = open(&path, None);
            let p = read(&session, id).unwrap();
            assert_eq!(p.title.as_deref(), Some("A New Title"));
            assert_eq!(p.author.as_deref(), Some("Ann Lee, Bo Chen"));
            assert_eq!(p.subject.as_deref(), Some("Line one\nLine two"));
            assert_eq!(p.keywords.as_deref(), Some("money, letters"));
            assert_eq!(p.date, parse_date("2019-05-17").ok());
            assert!(!path.with_extension("pdf.redsnout-editor-saving").exists());
            // Clearing a property removes it.
            let clear = Changes {
                info: vec![("Keywords", String::new())],
                ..Changes::default()
            };
            save(&path, None, &clear).unwrap();
            let (session, id) = open(&path, None);
            assert_eq!(read(&session, id).unwrap().keywords, None);
        }
    }

    #[test]
    fn bookmarks_are_renamed_deleted_and_added() {
        for path in copies_of("t2", "12_standards_ietf_rfc9110.pdf") {
            let (session, id) = open(&path, None);
            let before = read(&session, id).unwrap().bookmarks;
            assert!(before.len() > 10, "it has an outline");
            let renamed = before[1].path.clone();
            let deleted = before.last().unwrap().path.clone();
            assert_ne!(renamed, deleted);
            let changes = Changes {
                renames: vec![(renamed.clone(), "Renamed one".into())],
                deletes: vec![deleted.clone()],
                adds: vec![("Mine".into(), 4)],
                ..Changes::default()
            };
            save(&path, None, &changes).unwrap();
            let (session, id) = open(&path, None);
            let after = read(&session, id).unwrap().bookmarks;
            // Everything else is as it was: the same entries, in order, minus the deleted one
            // and its children, plus the new one at the end.
            let gone = &deleted;
            let mut expected: Vec<(String, Option<usize>)> = before
                .iter()
                .filter(|b| !b.path.starts_with(gone))
                .map(|b| {
                    let title = if b.path == renamed {
                        "Renamed one".to_string()
                    } else {
                        b.title.clone()
                    };
                    (title, b.page)
                })
                .collect();
            expected.push(("Mine".into(), Some(4)));
            let got: Vec<(String, Option<usize>)> =
                after.iter().map(|b| (b.title.clone(), b.page)).collect();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn a_password_is_set_needed_and_removed() {
        for path in copies_of("t3", "17_stress_rotated_pages.pdf") {
            let original = std::fs::read(&path).unwrap();
            assert!(!maybe_protected(&original));
            save(
                &path,
                None,
                &Changes {
                    password: PasswordChange::Set("s3cret".into()),
                    ..Changes::default()
                },
            )
            .unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(maybe_protected(&bytes));
            assert_eq!(probe("t.pdf", &bytes, None), Lock::Needed);
            assert_eq!(probe("t.pdf", &bytes, Some("nope")), Lock::Wrong);
            assert_eq!(probe("t.pdf", &bytes, Some("s3cret")), Lock::Open);
            // Changing a protected file keeps it protected.
            save(
                &path,
                Some("s3cret"),
                &Changes {
                    info: vec![("Title", "Locked".into())],
                    ..Changes::default()
                },
            )
            .unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(probe("t.pdf", &bytes, None), Lock::Needed);
            save(
                &path,
                Some("s3cret"),
                &Changes {
                    password: PasswordChange::Remove,
                    ..Changes::default()
                },
            )
            .unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(probe("t.pdf", &bytes, None), Lock::Open);
            let (session, id) = open(&path, None);
            assert_eq!(read(&session, id).unwrap().title.as_deref(), Some("Locked"));
        }
    }

    #[test]
    fn a_failed_change_writes_nothing() {
        for path in copies_of("t4", "17_stress_rotated_pages.pdf") {
            let before = std::fs::read(&path).unwrap();
            let changes = Changes {
                deletes: vec![vec![99]],
                ..Changes::default()
            };
            assert!(save(&path, None, &changes).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }
}
