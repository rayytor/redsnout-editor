//! What Redsnout Editor remembers between runs: the documents in the library, how
//! the reader shows pages, and for each document the page it was left on.
//!
//! One small file, `settings.ini` in Redsnout Editor's folder inside the user's config folder.

use gtk::glib;
use std::path::{Path, PathBuf};

const GROUP_LIBRARY: &str = "library";
const GROUP_READER: &str = "reader";
/// Each document read before has a group of its own, `[read 1]`, `[read 2]`, ...
const GROUP_READ_PREFIX: &str = "read ";
/// Each document with tags or a chosen cover has a group `[meta 1]`, `[meta 2]`, ...
const GROUP_META_PREFIX: &str = "meta ";
/// Each collection has a group `[collection 1]`, `[collection 2]`, ...
const GROUP_COLLECTION_PREFIX: &str = "collection ";
/// The longest a collection's name may be.
pub const COLLECTION_NAME_LENGTH: usize = 60;
/// The views the reader can be in, as written in the file.
const VIEWS: [&str; 3] = ["scroll", "single", "double"];
const DEFAULT_VIEW: &str = "scroll";
/// How many text colours are pinned in the colour popover.
pub const PINNED: usize = 4;
/// The pinned colours of a new settings file: black, red, blue, green.
pub const DEFAULT_PINNED: [[u8; 3]; PINNED] = [
    [0x00, 0x00, 0x00],
    [0xe0, 0x1b, 0x24],
    [0x1c, 0x71, 0xd8],
    [0x26, 0xa2, 0x69],
];

/// What is remembered about one document that has been opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub path: PathBuf,
    /// The page it was left on, counted from 0.
    pub page: usize,
    /// How many pages it had when it was last opened.
    pub pages: usize,
    /// A counter that grows with each opening: the larger, the more recent.
    opened: u64,
}

/// What is shown on a document's cover. Kept in Redsnout Editor's settings, never in the PDF.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CoverChoice {
    /// The first page.
    #[default]
    First,
    /// Another page of the document, counted from 0.
    Page(usize),
    /// A picture from a file.
    Image(PathBuf),
}

/// What is remembered about one document besides reading it: its tags and its cover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Meta {
    path: PathBuf,
    tags: Vec<String>,
    cover: CoverChoice,
}

/// A named set of documents that exists only inside Redsnout Editor. A document can be in any number of
/// collections; no file is copied or moved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collection {
    pub name: String,
    pub documents: Vec<PathBuf>,
}

/// A collection name from what was typed: spaces tidied and cut to [`COLLECTION_NAME_LENGTH`]
/// letters; `None` if nothing is left.
pub fn tidy_collection_name(text: &str) -> Option<String> {
    let name: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(COLLECTION_NAME_LENGTH)
        .collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// What the settings remembered about a document taken out of the library.
#[derive(Clone, Debug)]
pub struct RemovedDocument {
    path: PathBuf,
    index: Option<usize>,
    reading: Option<Reading>,
    meta: Option<Meta>,
    /// The collections it was in (by name) and its place in each.
    collections: Vec<(String, usize)>,
}

impl RemovedDocument {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub struct Settings {
    path: PathBuf,
    documents: Vec<PathBuf>,
    view: String,
    fit: bool,
    /// The pinned text colours, the first one first; always [`PINNED`] different ones.
    pinned: [[u8; 3]; PINNED],
    /// Preferred fallback font family for missing glyphs during text editing (`None` = automatic).
    fallback_font: Option<String>,
    /// Ruler measurement unit: `"mm"`, `"cm"`, `"in"`, or `"pt"`.
    ruler_unit: String,
    /// Whether top & left rulers are visible in the reader.
    show_rulers: bool,
    /// Whether the page grid overlay is visible.
    show_grid: bool,
    /// Whether dragging/resizing objects snaps to the grid.
    snap_to_grid: bool,
    /// Major grid cell spacing in PDF points.
    grid_spacing_pt: f64,
    readings: Vec<Reading>,
    meta: Vec<Meta>,
    collections: Vec<Collection>,
}

impl Settings {
    /// The user's own settings file. A missing or broken file gives empty settings.
    pub fn load() -> Settings {
        Settings::load_from(
            &glib::user_config_dir()
                .join("redsnout-editor")
                .join("settings.ini"),
        )
    }

    /// Settings from a given file; used by `load` and by the tests.
    pub fn load_from(path: &Path) -> Settings {
        let mut settings = Settings {
            path: path.to_path_buf(),
            documents: Vec::new(),
            view: DEFAULT_VIEW.to_string(),
            fit: true,
            pinned: DEFAULT_PINNED,
            fallback_font: None,
            ruler_unit: "mm".to_string(),
            show_rulers: false,
            show_grid: false,
            snap_to_grid: false,
            // 10 mm.
            grid_spacing_pt: 720.0 / 25.4,
            readings: Vec::new(),
            meta: Vec::new(),
            collections: Vec::new(),
        };
        let file = glib::KeyFile::new();
        if file.load_from_file(path, glib::KeyFileFlags::NONE).is_err() {
            return settings;
        }
        // One key per document (`1`, `2`, ...), so no separator character can ever clash
        // with a file name; GLib escapes the odd cases such as new lines itself.
        for number in 1.. {
            let Ok(item) = file.string(GROUP_LIBRARY, &number.to_string()) else {
                break;
            };
            let p = PathBuf::from(item.as_str());
            if p.is_absolute() && !settings.documents.contains(&p) {
                settings.documents.push(p);
            }
        }
        if let Ok(view) = file.string(GROUP_READER, "view")
            && VIEWS.contains(&view.as_str())
        {
            settings.view = view.to_string();
        }
        if let Ok(fit) = file.boolean(GROUP_READER, "fit") {
            settings.fit = fit;
        }
        if let Ok(list) = file.string(GROUP_READER, "pinned_colors") {
            settings.pinned = parse_pinned(list.as_str());
        }
        if let Ok(font) = file.string(GROUP_READER, "fallback_font") {
            let trimmed = font.trim();
            if !trimmed.is_empty() {
                settings.fallback_font = Some(trimmed.to_owned());
            }
        }
        if let Ok(unit) = file.string(GROUP_READER, "ruler_unit")
            && matches!(unit.as_str(), "mm" | "cm" | "in" | "pt")
        {
            settings.ruler_unit = unit.to_string();
        }
        if let Ok(rulers) = file.boolean(GROUP_READER, "show_rulers") {
            settings.show_rulers = rulers;
        }
        if let Ok(grid) = file.boolean(GROUP_READER, "show_grid") {
            settings.show_grid = grid;
        }
        if let Ok(snap) = file.boolean(GROUP_READER, "snap_to_grid") {
            settings.snap_to_grid = snap;
        }
        if let Ok(spacing) = file.double(GROUP_READER, "grid_spacing_pt")
            && spacing.is_finite()
            && (4.0..=288.0).contains(&spacing)
        {
            settings.grid_spacing_pt = spacing;
        }
        // Entries that are broken (no usable path) are skipped; a bad number counts as 0.
        for group in file.groups() {
            if !group.starts_with(GROUP_READ_PREFIX) {
                continue;
            }
            let group = group.as_str();
            let number = |key: &str| {
                file.string(group, key)
                    .ok()
                    .and_then(|v| v.trim().parse::<u64>().ok())
            };
            let Ok(item) = file.string(group, "path") else {
                continue;
            };
            let path = PathBuf::from(item.as_str());
            if !path.is_absolute() || settings.readings.iter().any(|r| r.path == path) {
                continue;
            }
            settings.readings.push(Reading {
                path,
                page: number("page").unwrap_or(0) as usize,
                pages: number("pages").unwrap_or(0) as usize,
                opened: number("opened").unwrap_or(0),
            });
        }
        for group in file.groups() {
            if !group.starts_with(GROUP_META_PREFIX) {
                continue;
            }
            let group = group.as_str();
            let Ok(item) = file.string(group, "path") else {
                continue;
            };
            let path = PathBuf::from(item.as_str());
            if !path.is_absolute() || settings.meta.iter().any(|m| m.path == path) {
                continue;
            }
            let mut tags = Vec::new();
            // One key per tag (`tag1`, `tag2`, ...), so no separator can clash with a tag.
            for number in 1.. {
                let Ok(tag) = file.string(group, &format!("tag{number}")) else {
                    break;
                };
                crate::props::add_tags(&mut tags, &tag.replace(',', " "));
            }
            let cover = if let Ok(image) = file.string(group, "cover_image") {
                CoverChoice::Image(PathBuf::from(image.as_str()))
            } else if let Some(page) = file
                .string(group, "cover_page")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
            {
                CoverChoice::Page(page)
            } else {
                CoverChoice::First
            };
            settings.meta.push(Meta { path, tags, cover });
        }
        let mut numbered: Vec<(u64, String)> = file
            .groups()
            .iter()
            .filter_map(|g| {
                let number = g.strip_prefix(GROUP_COLLECTION_PREFIX)?.parse().ok()?;
                Some((number, g.to_string()))
            })
            .collect();
        numbered.sort();
        for (_, group) in numbered {
            let Some(name) = file
                .string(&group, "name")
                .ok()
                .and_then(|n| tidy_collection_name(n.as_str()))
            else {
                continue;
            };
            if settings.collection_index(&name).is_some() {
                continue;
            }
            let mut documents: Vec<PathBuf> = Vec::new();
            for number in 1.. {
                let Ok(item) = file.string(&group, &format!("doc{number}")) else {
                    break;
                };
                let p = PathBuf::from(item.as_str());
                if p.is_absolute() && !documents.contains(&p) {
                    documents.push(p);
                }
            }
            settings.collections.push(Collection { name, documents });
        }
        settings
    }

    /// The documents in the library, the most recently added first.
    pub fn documents(&self) -> &[PathBuf] {
        &self.documents
    }

    /// Adds a document at the front. False if it is already in the library.
    pub fn add_document(&mut self, path: &Path) -> bool {
        let path = absolute(path);
        if self.documents.contains(&path) {
            return false;
        }
        self.documents.insert(0, path);
        true
    }

    /// Takes a document out, together with what is remembered about reading it.
    pub fn remove_document(&mut self, path: &Path) {
        let path = absolute(path);
        self.documents.retain(|p| *p != path);
        self.readings.retain(|r| r.path != path);
        self.meta.retain(|m| m.path != path);
        for c in &mut self.collections {
            c.documents.retain(|p| *p != path);
        }
    }

    /// Takes a document out like [`remove_document`](Self::remove_document) and hands back
    /// everything that was remembered about it, so that [`restore_document`](Self::restore_document)
    /// can put it back (the Undo of a removal).
    pub fn take_document(&mut self, path: &Path) -> RemovedDocument {
        let path = absolute(path);
        let removed = RemovedDocument {
            index: self.documents.iter().position(|p| *p == path),
            reading: self.readings.iter().find(|r| r.path == path).cloned(),
            meta: self.meta.iter().find(|m| m.path == path).cloned(),
            collections: self
                .collections
                .iter()
                .filter_map(|c| {
                    c.documents
                        .iter()
                        .position(|p| *p == path)
                        .map(|i| (c.name.clone(), i))
                })
                .collect(),
            path: path.clone(),
        };
        self.remove_document(&path);
        removed
    }

    /// Puts a removed document back where it was. Returns the place it has among the
    /// documents (`None` if it was never in the library or is there already).
    pub fn restore_document(&mut self, removed: &RemovedDocument) -> Option<usize> {
        let index = removed.index?;
        if self.documents.contains(&removed.path) {
            return None;
        }
        let index = index.min(self.documents.len());
        self.documents.insert(index, removed.path.clone());
        if let Some(r) = &removed.reading {
            self.readings.push(r.clone());
        }
        if let Some(m) = &removed.meta {
            self.meta.push(m.clone());
        }
        for (name, i) in &removed.collections {
            if let Some(c) = self.collections.iter_mut().find(|c| c.name == *name) {
                c.documents
                    .insert((*i).min(c.documents.len()), removed.path.clone());
            }
        }
        Some(index)
    }

    // ---- Collections ----

    fn collection_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.collections
            .iter()
            .position(|c| c.name.to_lowercase() == wanted)
    }

    /// The collections, in the order they were made.
    pub fn collections(&self) -> &[Collection] {
        &self.collections
    }

    /// The documents of a collection (any letter case in `name`), in the order they were added.
    pub fn collection_documents(&self, name: &str) -> Vec<PathBuf> {
        self.collection_index(name)
            .map_or_else(Vec::new, |i| self.collections[i].documents.clone())
    }

    /// The names of the collections a document is in, in the order the collections were made.
    pub fn collections_of(&self, path: &Path) -> Vec<String> {
        let path = absolute(path);
        self.collections
            .iter()
            .filter(|c| c.documents.contains(&path))
            .map(|c| c.name.clone())
            .collect()
    }

    /// Makes an empty collection and gives back its (tidied) name. Names are unique, letter
    /// case ignored.
    pub fn create_collection(&mut self, name: &str) -> Result<String, String> {
        let name = tidy_collection_name(name).ok_or("A collection needs a name.")?;
        if self.collection_index(&name).is_some() {
            return Err(format!("There is a collection called {name} already."));
        }
        self.collections.push(Collection {
            name: name.clone(),
            documents: Vec::new(),
        });
        Ok(name)
    }

    /// Gives a collection another name; the documents stay. Returns the new name.
    pub fn rename_collection(&mut self, old: &str, new: &str) -> Result<String, String> {
        let new = tidy_collection_name(new).ok_or("A collection needs a name.")?;
        let i = self
            .collection_index(old)
            .ok_or_else(|| format!("There is no collection called {old}."))?;
        if self.collection_index(&new).is_some_and(|j| j != i) {
            return Err(format!("There is a collection called {new} already."));
        }
        self.collections[i].name = new.clone();
        Ok(new)
    }

    /// Deletes a collection. The documents stay in the library.
    pub fn delete_collection(&mut self, name: &str) {
        if let Some(i) = self.collection_index(name) {
            self.collections.remove(i);
        }
    }

    /// Puts documents of the library into a collection; ones that are in it already, and
    /// ones that are not in the library, are left out. Returns how many were added.
    pub fn add_to_collection(&mut self, name: &str, paths: &[PathBuf]) -> usize {
        let Some(i) = self.collection_index(name) else {
            return 0;
        };
        let mut added = 0;
        for path in paths {
            let path = absolute(path);
            if self.documents.contains(&path) && !self.collections[i].documents.contains(&path) {
                self.collections[i].documents.push(path);
                added += 1;
            }
        }
        added
    }

    /// Takes documents out of a collection (they stay in the library). Returns how many went.
    pub fn remove_from_collection(&mut self, name: &str, paths: &[PathBuf]) -> usize {
        let Some(i) = self.collection_index(name) else {
            return 0;
        };
        let before = self.collections[i].documents.len();
        let gone: Vec<PathBuf> = paths.iter().map(|p| absolute(p)).collect();
        self.collections[i].documents.retain(|p| !gone.contains(p));
        before - self.collections[i].documents.len()
    }

    /// The tags of a document, in the order they were added.
    pub fn tags(&self, path: &Path) -> Vec<String> {
        let path = absolute(path);
        self.meta
            .iter()
            .find(|m| m.path == path)
            .map_or_else(Vec::new, |m| m.tags.clone())
    }

    /// Replaces the tags of a document. Tags are tidied and repeats (in any letter case)
    /// dropped.
    pub fn set_tags(&mut self, path: &Path, tags: &[String]) {
        let mut tidy = Vec::new();
        for tag in tags {
            crate::props::add_tags(&mut tidy, &tag.replace(',', " "));
        }
        self.meta_mut(path).tags = tidy;
        self.drop_empty_meta();
    }

    /// Every tag used by any document, once each (letter case ignored), in alphabetical order.
    pub fn all_tags(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for tag in self.meta.iter().flat_map(|m| &m.tags) {
            if !all.iter().any(|t| t.to_lowercase() == tag.to_lowercase()) {
                all.push(tag.clone());
            }
        }
        all.sort_by_key(|t| t.to_lowercase());
        all
    }

    /// What the cover of a document shows.
    pub fn cover(&self, path: &Path) -> CoverChoice {
        let path = absolute(path);
        self.meta
            .iter()
            .find(|m| m.path == path)
            .map_or(CoverChoice::First, |m| m.cover.clone())
    }

    pub fn set_cover(&mut self, path: &Path, cover: CoverChoice) {
        self.meta_mut(path).cover = cover;
        self.drop_empty_meta();
    }

    fn meta_mut(&mut self, path: &Path) -> &mut Meta {
        let path = absolute(path);
        if let Some(i) = self.meta.iter().position(|m| m.path == path) {
            return &mut self.meta[i];
        }
        self.meta.push(Meta {
            path,
            ..Meta::default()
        });
        self.meta.last_mut().expect("just pushed")
    }

    /// A document with no tags and the first page as cover has nothing to remember.
    fn drop_empty_meta(&mut self) {
        self.meta
            .retain(|m| !m.tags.is_empty() || m.cover != CoverChoice::First);
    }

    /// How the reader shows pages: "scroll", "single" or "double".
    pub fn view(&self) -> &str {
        &self.view
    }

    /// Anything but one of the three known views is ignored.
    pub fn set_view(&mut self, view: &str) {
        if VIEWS.contains(&view) {
            self.view = view.to_string();
        }
    }

    /// Whether the zoom is "fit the window" (a manual zoom is not remembered).
    // The reader no longer asks: every document opens fitted to the window.
    #[allow(dead_code)]
    pub fn fit(&self) -> bool {
        self.fit
    }

    #[allow(dead_code)]
    pub fn set_fit(&mut self, fit: bool) {
        self.fit = fit;
    }

    /// The pinned text colours, the first one first.
    pub fn pinned_colors(&self) -> [[u8; 3]; PINNED] {
        self.pinned
    }

    /// Pins a colour in the first place; the others move one place along and the last one
    /// drops out. A colour that is pinned already only moves to the front.
    pub fn pin_color(&mut self, color: [u8; 3]) {
        self.pinned = pin_first(self.pinned, color);
    }

    /// Preferred fallback font family for missing glyphs (`None` = automatic).
    pub fn fallback_font(&self) -> Option<&str> {
        self.fallback_font.as_deref()
    }

    pub fn set_fallback_font(&mut self, family: Option<String>) {
        self.fallback_font = family.and_then(|f| {
            let trimmed = f.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
    }

    /// Ruler measurement unit name (`"mm"`, `"cm"`, `"in"`, or `"pt"`).
    pub fn ruler_unit(&self) -> &str {
        &self.ruler_unit
    }

    pub fn set_ruler_unit(&mut self, unit: &str) {
        if matches!(unit, "mm" | "cm" | "in" | "pt") {
            self.ruler_unit = unit.to_owned();
        }
    }

    pub fn show_rulers(&self) -> bool {
        self.show_rulers
    }

    pub fn set_show_rulers(&mut self, show: bool) {
        self.show_rulers = show;
    }

    pub fn show_grid(&self) -> bool {
        self.show_grid
    }

    pub fn set_show_grid(&mut self, show: bool) {
        self.show_grid = show;
    }

    pub fn snap_to_grid(&self) -> bool {
        self.snap_to_grid
    }

    pub fn set_snap_to_grid(&mut self, snap: bool) {
        self.snap_to_grid = snap;
    }

    pub fn grid_spacing_pt(&self) -> f64 {
        self.grid_spacing_pt
    }

    pub fn set_grid_spacing_pt(&mut self, pt: f64) {
        if pt.is_finite() {
            self.grid_spacing_pt = pt.clamp(4.0, 288.0);
        }
    }

    /// A document is being opened with `pages` pages: it becomes the most recent one. The
    /// page it was left on is kept.
    pub fn record_open(&mut self, path: &Path, pages: usize) {
        let path = absolute(path);
        let opened = self.readings.iter().map(|r| r.opened).max().unwrap_or(0) + 1;
        match self.readings.iter_mut().find(|r| r.path == path) {
            Some(r) => {
                r.pages = pages;
                r.opened = opened;
            }
            None => self.readings.push(Reading {
                path,
                page: 0,
                pages,
                opened,
            }),
        }
    }

    /// Remembers the page (from 0) a document that was opened is left on.
    pub fn set_page(&mut self, path: &Path, page: usize) {
        let path = absolute(path);
        if let Some(r) = self.readings.iter_mut().find(|r| r.path == path) {
            r.page = page;
        }
    }

    /// Remembers how many pages a document has (it changed when pages were deleted or added
    /// and the file was saved), and keeps the remembered page inside it.
    pub fn set_pages(&mut self, path: &Path, pages: usize) {
        let path = absolute(path);
        if let Some(r) = self.readings.iter_mut().find(|r| r.path == path) {
            r.pages = pages;
            r.page = r.page.min(pages.saturating_sub(1));
        }
    }

    /// The page to open a document with `pages` pages at: the remembered one, but never
    /// past the last page (the file may have changed since).
    pub fn last_page(&self, path: &Path, pages: usize) -> usize {
        let path = absolute(path);
        self.readings
            .iter()
            .find(|r| r.path == path)
            .map_or(0, |r| r.page)
            .min(pages.saturating_sub(1))
    }

    /// The page document `path` was left on, counted from 0; `None` if it was never opened.
    pub fn left_on(&self, path: &Path) -> Option<usize> {
        let path = absolute(path);
        self.readings
            .iter()
            .find(|r| r.path == path)
            .map(|r| r.page.min(r.pages.saturating_sub(1)))
    }

    /// The documents that were opened, the most recent first.
    pub fn recent(&self) -> Vec<&Reading> {
        let mut list: Vec<&Reading> = self.readings.iter().collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.opened));
        list
    }

    /// Writes the file. It goes to a temporary file first and is renamed over the old one,
    /// so a crash half-way never leaves a broken settings file.
    pub fn save(&self) -> Result<(), String> {
        let file = glib::KeyFile::new();
        for (i, p) in self.documents.iter().enumerate() {
            file.set_string(GROUP_LIBRARY, &(i + 1).to_string(), &p.to_string_lossy());
        }
        file.set_string(GROUP_READER, "view", &self.view);
        file.set_boolean(GROUP_READER, "fit", self.fit);
        file.set_string(GROUP_READER, "pinned_colors", &format_pinned(&self.pinned));
        if let Some(font) = &self.fallback_font {
            file.set_string(GROUP_READER, "fallback_font", font);
        }
        file.set_string(GROUP_READER, "ruler_unit", &self.ruler_unit);
        file.set_boolean(GROUP_READER, "show_rulers", self.show_rulers);
        file.set_boolean(GROUP_READER, "show_grid", self.show_grid);
        file.set_boolean(GROUP_READER, "snap_to_grid", self.snap_to_grid);
        file.set_double(GROUP_READER, "grid_spacing_pt", self.grid_spacing_pt);
        for (i, r) in self.readings.iter().enumerate() {
            let group = format!("{GROUP_READ_PREFIX}{}", i + 1);
            file.set_string(&group, "path", &r.path.to_string_lossy());
            file.set_string(&group, "page", &r.page.to_string());
            file.set_string(&group, "pages", &r.pages.to_string());
            file.set_string(&group, "opened", &r.opened.to_string());
        }
        for (i, m) in self.meta.iter().enumerate() {
            let group = format!("{GROUP_META_PREFIX}{}", i + 1);
            file.set_string(&group, "path", &m.path.to_string_lossy());
            for (n, tag) in m.tags.iter().enumerate() {
                file.set_string(&group, &format!("tag{}", n + 1), tag);
            }
            match &m.cover {
                CoverChoice::First => {}
                CoverChoice::Page(n) => file.set_string(&group, "cover_page", &n.to_string()),
                CoverChoice::Image(p) => {
                    file.set_string(&group, "cover_image", &p.to_string_lossy());
                }
            }
        }
        for (i, c) in self.collections.iter().enumerate() {
            let group = format!("{GROUP_COLLECTION_PREFIX}{}", i + 1);
            file.set_string(&group, "name", &c.name);
            for (n, p) in c.documents.iter().enumerate() {
                file.set_string(&group, &format!("doc{}", n + 1), &p.to_string_lossy());
            }
        }

        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", self.path.display());
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder).map_err(|e| fail(&e))?;
        }
        let mut temporary = self.path.as_os_str().to_owned();
        temporary.push(".saving");
        std::fs::write(&temporary, file.to_data().as_bytes()).map_err(|e| fail(&e))?;
        if let Err(e) = std::fs::rename(&temporary, &self.path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(fail(&e));
        }
        Ok(())
    }
}

/// `color` in the first place of `pinned`, the rest following in their order without it.
fn pin_first(pinned: [[u8; 3]; PINNED], color: [u8; 3]) -> [[u8; 3]; PINNED] {
    let mut result = pinned;
    result[0] = color;
    let mut next = 1;
    for old in pinned {
        if old != color && next < PINNED {
            result[next] = old;
            next += 1;
        }
    }
    result
}

/// The colours as written in the file: hex codes without `#`, separated by `;`.
fn format_pinned(colors: &[[u8; 3]]) -> String {
    colors
        .iter()
        .map(|[r, g, b]| format!("{r:02x}{g:02x}{b:02x}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// The pinned colours from a line of the file. Entries that are not a hex code of six digits
/// (a `#` in front is allowed) and repeats are skipped; missing places are filled with the
/// default colours that are not there yet.
fn parse_pinned(list: &str) -> [[u8; 3]; PINNED] {
    let mut colors: Vec<[u8; 3]> = Vec::new();
    for item in list.split(';') {
        let hex = item.trim().trim_start_matches('#');
        if hex.len() != 6 || !hex.is_ascii() {
            continue;
        }
        let part = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        if let (Some(r), Some(g), Some(b)) = (part(0), part(2), part(4))
            && !colors.contains(&[r, g, b])
        {
            colors.push([r, g, b]);
        }
    }
    for default in DEFAULT_PINNED {
        if !colors.contains(&default) {
            colors.push(default);
        }
    }
    let mut result = DEFAULT_PINNED;
    result.copy_from_slice(&colors[..PINNED]);
    result
}

/// A path made absolute without touching the disk (no symlink resolving, so the file need
/// not exist).
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_file(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("redsnout-editor-settings-{name}"));
        let _ = std::fs::remove_dir_all(&folder);
        folder.join("redsnout-editor").join("settings.ini")
    }

    #[test]
    fn missing_file_gives_empty_settings() {
        let s = Settings::load_from(&fresh_file("missing"));
        assert!(s.documents().is_empty());
    }

    #[test]
    fn awkward_names_survive_a_round_trip() {
        let path = fresh_file("awkward");
        let names = [
            "/home/u/Belgeler/Şişli, İş; Çağrı özet.pdf",
            "/home/u/a;b;c.pdf",
            "/home/u/with, commas and  spaces .pdf",
            "/home/u/back\\slash.pdf",
            "/home/u/new\nline.pdf",
        ];
        let mut s = Settings::load_from(&path);
        for n in names {
            assert!(s.add_document(Path::new(n)));
        }
        s.save().unwrap();
        let back = Settings::load_from(&path);
        let mut expected: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        expected.reverse();
        assert_eq!(back.documents(), expected.as_slice());
    }

    #[test]
    fn no_duplicates_and_newest_first() {
        let mut s = Settings::load_from(&fresh_file("order"));
        assert!(s.add_document(Path::new("/a.pdf")));
        assert!(s.add_document(Path::new("/b.pdf")));
        assert!(!s.add_document(Path::new("/a.pdf")));
        assert_eq!(
            s.documents(),
            [PathBuf::from("/b.pdf"), PathBuf::from("/a.pdf")]
        );
    }

    #[test]
    fn relative_paths_are_stored_absolute() {
        let mut s = Settings::load_from(&fresh_file("relative"));
        s.add_document(Path::new("x.pdf"));
        assert!(s.documents()[0].is_absolute());
    }

    #[test]
    fn remove_takes_the_document_out() {
        let path = fresh_file("remove");
        let mut s = Settings::load_from(&path);
        s.add_document(Path::new("/a.pdf"));
        s.add_document(Path::new("/b.pdf"));
        s.remove_document(Path::new("/a.pdf"));
        s.remove_document(Path::new("/not-there.pdf"));
        s.save().unwrap();
        assert_eq!(
            Settings::load_from(&path).documents(),
            [PathBuf::from("/b.pdf")]
        );
    }

    #[test]
    fn broken_file_gives_empty_settings() {
        let path = fresh_file("broken");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"this is [not an ini\n\x00\xff garbage").unwrap();
        let s = Settings::load_from(&path);
        assert!(s.documents().is_empty());
    }

    #[test]
    fn saving_leaves_no_temporary_file() {
        let path = fresh_file("temp");
        Settings::load_from(&path).save().unwrap();
        let count = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(count, 1);
    }

    #[test]
    fn reading_is_remembered_and_the_newest_comes_first() {
        let path = fresh_file("reading");
        let mut s = Settings::load_from(&path);
        s.add_document(Path::new("/a.pdf"));
        s.add_document(Path::new("/b.pdf"));
        s.record_open(Path::new("/a.pdf"), 40);
        s.set_page(Path::new("/a.pdf"), 7);
        s.record_open(Path::new("/b.pdf"), 10);
        s.set_page(Path::new("/b.pdf"), 3);
        // Opening a again makes it the newest and keeps its page.
        s.record_open(Path::new("/a.pdf"), 41);
        s.save().unwrap();
        let back = Settings::load_from(&path);
        let recent = back.recent();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].path, PathBuf::from("/a.pdf"));
        assert_eq!((recent[0].page, recent[0].pages), (7, 41));
        assert_eq!(recent[1].path, PathBuf::from("/b.pdf"));
        assert_eq!((recent[1].page, recent[1].pages), (3, 10));
    }

    #[test]
    fn a_page_past_the_end_is_clamped() {
        let mut s = Settings::load_from(&fresh_file("clamp"));
        assert_eq!(s.last_page(Path::new("/never.pdf"), 10), 0);
        s.record_open(Path::new("/a.pdf"), 50);
        s.set_page(Path::new("/a.pdf"), 49);
        assert_eq!(s.last_page(Path::new("/a.pdf"), 50), 49);
        assert_eq!(s.last_page(Path::new("/a.pdf"), 20), 19);
        assert_eq!(s.last_page(Path::new("/a.pdf"), 0), 0);
    }

    #[test]
    fn removing_a_document_forgets_its_reading() {
        let path = fresh_file("forget");
        let mut s = Settings::load_from(&path);
        s.add_document(Path::new("/a.pdf"));
        s.record_open(Path::new("/a.pdf"), 5);
        s.remove_document(Path::new("/a.pdf"));
        assert!(s.recent().is_empty());
        s.save().unwrap();
        assert!(Settings::load_from(&path).recent().is_empty());
    }

    #[test]
    fn view_and_fit_default_and_round_trip() {
        let path = fresh_file("view");
        let mut s = Settings::load_from(&path);
        assert_eq!((s.view(), s.fit()), ("scroll", true));
        s.set_view("double");
        s.set_view("nonsense");
        s.set_fit(false);
        s.save().unwrap();
        let back = Settings::load_from(&path);
        assert_eq!((back.view(), back.fit()), ("double", false));
    }

    #[test]
    fn an_old_file_and_broken_entries_still_load() {
        let path = fresh_file("old");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "[library]\n1=/a.pdf\n2=/b.pdf\n[look]\ntheme=sepia\n\
             [reader]\nview=sideways\nfit=maybe\n\
             [read 1]\npath=relative.pdf\npage=3\n\
             [read 2]\npage=3\n\
             [read 3]\npath=/a.pdf\npage=banana\npages=-4\nopened=x\n\
             [read x]\npath=/b.pdf\npage=2\npages=9\nopened=4\n\
             [read 4]\npath=/a.pdf\npage=8\n",
        )
        .unwrap();
        let s = Settings::load_from(&path);
        assert_eq!(s.documents().len(), 2);
        assert_eq!((s.view(), s.fit()), ("scroll", true));
        let recent = s.recent();
        assert_eq!(recent.len(), 2);
        let a = recent
            .iter()
            .find(|r| r.path == Path::new("/a.pdf"))
            .unwrap();
        assert_eq!((a.page, a.pages), (0, 0));
        let b = recent
            .iter()
            .find(|r| r.path == Path::new("/b.pdf"))
            .unwrap();
        assert_eq!((b.page, b.pages), (2, 9));
    }

    #[test]
    fn pinned_colours_default_move_to_the_front_and_round_trip() {
        let path = fresh_file("pinned");
        let mut s = Settings::load_from(&path);
        assert_eq!(s.pinned_colors(), DEFAULT_PINNED);
        let purple = [0x81, 0x3d, 0x9c];
        s.pin_color(purple);
        assert_eq!(
            s.pinned_colors(),
            [
                purple,
                DEFAULT_PINNED[0],
                DEFAULT_PINNED[1],
                DEFAULT_PINNED[2]
            ]
        );
        // Already pinned: it only moves to the front, never twice.
        s.pin_color(DEFAULT_PINNED[1]);
        assert_eq!(
            s.pinned_colors(),
            [
                DEFAULT_PINNED[1],
                purple,
                DEFAULT_PINNED[0],
                DEFAULT_PINNED[2]
            ]
        );
        s.pin_color(DEFAULT_PINNED[1]);
        assert_eq!(s.pinned_colors()[0], DEFAULT_PINNED[1]);
        assert_eq!(s.pinned_colors()[1], purple);
        s.save().unwrap();
        assert_eq!(
            Settings::load_from(&path).pinned_colors(),
            s.pinned_colors()
        );
    }

    #[test]
    fn garbage_pinned_colours_are_skipped_and_filled_up() {
        let red = DEFAULT_PINNED[1];
        for (text, expected) in [
            ("", DEFAULT_PINNED),
            ("nonsense;;12345;1234567;zzzzzz;#12", DEFAULT_PINNED),
            (
                "#1a5fb4; 1A5FB4 ;e01b24;ééééé",
                [
                    [0x1a, 0x5f, 0xb4],
                    red,
                    DEFAULT_PINNED[0],
                    DEFAULT_PINNED[2],
                ],
            ),
            (
                "000001;000002;000003;000004;000005",
                [[0, 0, 1], [0, 0, 2], [0, 0, 3], [0, 0, 4]],
            ),
        ] {
            assert_eq!(parse_pinned(text), expected, "{text:?}");
        }
        let path = fresh_file("garbage-pinned");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[reader]\npinned_colors=\\\\;;x\n").unwrap();
        assert_eq!(Settings::load_from(&path).pinned_colors(), DEFAULT_PINNED);
    }
    #[test]
    fn the_page_count_and_the_remembered_page_follow_a_changed_file() {
        let mut s = Settings::load_from(&fresh_file("pages"));
        s.record_open(Path::new("/a.pdf"), 10);
        s.set_page(Path::new("/a.pdf"), 9);
        s.set_pages(Path::new("/a.pdf"), 6);
        let r = s.recent()[0];
        assert_eq!((r.pages, r.page), (6, 5));
        s.set_pages(Path::new("/other.pdf"), 3);
        assert_eq!(s.recent().len(), 1);
    }

    #[test]
    fn tags_and_covers_round_trip() {
        let file = fresh_file("tags-covers");
        let mut s = Settings::load_from(&file);
        let (a, b) = (
            Path::new("/docs/a.pdf"),
            Path::new("/docs/b; odd, name.pdf"),
        );
        s.add_document(a);
        s.add_document(b);
        s.set_tags(
            a,
            &["Work".into(), "To Read".into(), "work".into(), "  ".into()],
        );
        s.set_tags(b, &["Sci-Fi; odd".into(), "Receipts".into()]);
        s.set_cover(a, CoverChoice::Page(7));
        s.set_cover(b, CoverChoice::Image(PathBuf::from("/pics/c over;1.png")));
        s.save().unwrap();
        let back = Settings::load_from(&file);
        assert_eq!(back.tags(a), ["Work", "To Read"]);
        assert_eq!(back.tags(b), ["Sci-Fi; odd", "Receipts"]);
        assert_eq!(back.cover(a), CoverChoice::Page(7));
        assert_eq!(
            back.cover(b),
            CoverChoice::Image(PathBuf::from("/pics/c over;1.png"))
        );
        assert_eq!(
            back.all_tags(),
            ["Receipts", "Sci-Fi; odd", "To Read", "Work"]
        );
        assert_eq!(back.cover(Path::new("/docs/none.pdf")), CoverChoice::First);
        assert!(back.tags(Path::new("/docs/none.pdf")).is_empty());
    }

    #[test]
    fn tags_and_cover_go_with_the_document_and_empty_ones_are_not_kept() {
        let file = fresh_file("tags-removed");
        let mut s = Settings::load_from(&file);
        let a = Path::new("/docs/a.pdf");
        s.add_document(a);
        s.set_tags(a, &["Work".into()]);
        s.set_cover(a, CoverChoice::Page(2));
        s.remove_document(a);
        assert!(s.tags(a).is_empty());
        assert_eq!(s.cover(a), CoverChoice::First);
        // Back to nothing: nothing is written for it.
        s.add_document(a);
        s.set_tags(a, &["Work".into()]);
        s.set_tags(a, &[]);
        s.save().unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("[meta"), "{text}");
    }

    #[test]
    fn collections_are_made_renamed_and_deleted() {
        let path = fresh_file("collections");
        let mut s = Settings::load_from(&path);
        for d in ["/a.pdf", "/b.pdf", "/c.pdf"] {
            s.add_document(Path::new(d));
        }
        assert_eq!(
            s.create_collection("  Work   files ").unwrap(),
            "Work files"
        );
        assert!(s.create_collection("work FILES").is_err());
        assert!(s.create_collection("   ").is_err());
        s.create_collection("Tax").unwrap();
        // One document in several collections; repeats and strangers are not added.
        let a = PathBuf::from("/a.pdf");
        let b = PathBuf::from("/b.pdf");
        assert_eq!(
            s.add_to_collection("Work files", &[a.clone(), b.clone(), a.clone()]),
            2
        );
        assert_eq!(
            s.add_to_collection("work files", std::slice::from_ref(&a)),
            0
        );
        assert_eq!(
            s.add_to_collection("Tax", &[a.clone(), "/zzz.pdf".into()]),
            1
        );
        assert_eq!(s.collections_of(&a), ["Work files", "Tax"]);
        assert_eq!(s.collections_of(&b), ["Work files"]);
        assert!(s.collections_of(Path::new("/c.pdf")).is_empty());
        // Renaming keeps the documents and the names stay unique.
        assert!(s.rename_collection("Tax", "WORK FILES").is_err());
        assert_eq!(s.rename_collection("Tax", "Taxes").unwrap(), "Taxes");
        assert_eq!(s.rename_collection("Taxes", "taxes").unwrap(), "taxes");
        assert_eq!(s.collection_documents("TAXES"), std::slice::from_ref(&a));
        // Leaving a collection keeps the document in the library.
        assert_eq!(
            s.remove_from_collection("Work files", std::slice::from_ref(&a)),
            1
        );
        assert_eq!(
            s.remove_from_collection("Work files", std::slice::from_ref(&a)),
            0
        );
        assert_eq!(s.collections_of(&a), ["taxes"]);
        assert!(s.documents().contains(&a));
        // Removing a document from the library takes it out of every collection.
        s.remove_document(&a);
        assert!(s.collections_of(&a).is_empty());
        s.delete_collection("Work FILES");
        assert_eq!(s.collections().len(), 1);
        assert!(s.documents().contains(&b));
    }

    #[test]
    fn a_removed_document_comes_back_with_its_place_tags_and_collections() {
        let path = fresh_file("undo-removal");
        let mut s = Settings::load_from(&path);
        let (a, b, c) = (
            PathBuf::from("/a.pdf"),
            PathBuf::from("/b.pdf"),
            PathBuf::from("/c.pdf"),
        );
        for p in [&c, &b, &a] {
            s.add_document(p);
        }
        s.create_collection("Work").unwrap();
        s.add_to_collection("Work", &[a.clone(), b.clone()]);
        s.set_tags(&b, &["tax".to_string()]);
        let before = s.documents().to_vec();
        let removed = s.take_document(&b);
        assert_eq!(s.documents(), [a.clone(), c.clone()]);
        assert!(s.collections_of(&b).is_empty());
        assert_eq!(s.restore_document(&removed), Some(1));
        assert_eq!(s.documents(), before);
        assert_eq!(s.collections_of(&b), ["Work"]);
        assert_eq!(s.tags(&b), ["tax"]);
        // Restoring twice adds nothing.
        assert_eq!(s.restore_document(&removed), None);
        assert_eq!(s.documents().len(), 3);
        // Several taken out one after the other come back in their places when restored
        // in the opposite order.
        let taken: Vec<RemovedDocument> = [&a, &b].iter().map(|p| s.take_document(p)).collect();
        assert_eq!(s.documents(), std::slice::from_ref(&c));
        for r in taken.iter().rev() {
            s.restore_document(r);
        }
        assert_eq!(s.documents(), before);
        assert_eq!(s.collections_of(&a), ["Work"]);
        assert_eq!(s.collection_documents("Work"), [a.clone(), b.clone()]);
    }

    #[test]
    fn collections_survive_a_round_trip_with_awkward_names() {
        let path = fresh_file("collections-round");
        let mut s = Settings::load_from(&path);
        let docs = [
            "/home/u/a;b.pdf",
            "/home/u/new\nline,x.pdf",
            "/home/u/Şişli.pdf",
        ];
        for d in docs {
            s.add_document(Path::new(d));
        }
        let names = ["Çalışma; [özel], \\ =x", "Second one", "[collection 1]"];
        for n in names {
            s.create_collection(n).unwrap();
        }
        let docs: Vec<PathBuf> = docs.iter().map(PathBuf::from).collect();
        s.add_to_collection(names[0], &docs);
        s.add_to_collection(names[2], &docs[1..2]);
        s.save().unwrap();
        let back = Settings::load_from(&path);
        let got: Vec<&str> = back.collections().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(got, names);
        assert_eq!(back.collection_documents(names[0]), docs);
        assert_eq!(back.collection_documents(names[1]), Vec::<PathBuf>::new());
        assert_eq!(back.collection_documents(names[2]), docs[1..2]);
    }
}
