//! Changing a picture where it is: cropping, replacing, saving it to a file, copying it, and
//! editing it in another program.

use super::*;
use pdfcraft_engine::ImageEdit;
use std::time::SystemTime;

/// A picture open in another program: the file it was written to, and what was in it.
pub(super) struct Outside {
    path: PathBuf,
    changed: Option<SystemTime>,
    page: usize,
    /// The picture as a file, to find it again on the page.
    bytes: Vec<u8>,
}

/// How often the file of a picture open in another program is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(500);

impl PageView {
    /// The frame that says which part of the selected picture stays comes up.
    pub fn start_crop(&self) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        if !item.is_picture() {
            self.report("Select one picture to crop it.");
            return;
        }
        self.objects.crop.set(Some(item.rect));
        self.show_objects();
    }

    pub fn cancel_crop(&self) {
        self.objects.crop.set(None);
        self.show_objects();
    }

    pub fn apply_crop(&self) {
        let Some(keep) = self.objects.crop.take() else {
            return;
        };
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        let page = self.objects.page.get();
        // Nothing taken off is no change.
        if objects::off_by(item.rect, keep) < 0.5 {
            self.show_objects();
            return;
        }
        let (Some(index), Some(user)) = (self.image_index(page, item), self.user_rect(page, keep))
        else {
            return;
        };
        let edit = Edit::EditPageImage {
            page,
            index,
            change: ImageEdit::Crop(user),
        };
        self.apply_object_edit(edit, vec![(item.clone(), keep)]);
    }

    /// Shows the whole picture again.
    pub fn remove_crop(&self) {
        self.change_image(ImageEdit::RemoveCrop);
    }

    /// Puts the picture in file `name` (`bytes`) in the place of the selected one. It keeps its
    /// own shape, as large as it can be inside the old picture's frame and in its middle: it
    /// was stretched to the old frame.
    pub fn replace_picture(&self, name: &str, bytes: Vec<u8>) {
        let Some((width, height)) = pdfcraft_engine::image_dimensions(&bytes) else {
            self.report(&format!("{name} is not a picture that can be placed"));
            return;
        };
        let replace = ImageEdit::Replace {
            name: name.to_owned(),
            bytes: Arc::new(bytes),
        };
        let items = self.chosen_items();
        let page = self.objects.page.get();
        let fitted = match items.as_slice() {
            [item] if item.is_picture() && !item.turned => {
                let rect = pictures::fit_inside(item.rect, (f64::from(width), f64::from(height)));
                let index = self.image_index(page, item);
                let user = self.user_rect(page, rect);
                index
                    .zip(user)
                    .map(|(index, user)| (item.clone(), index, rect, user))
            }
            _ => None,
        };
        let Some((item, index, rect, user)) = fitted else {
            self.change_image(replace);
            return;
        };
        // Already the same shape: nothing to fit.
        if objects::off_by(item.rect, rect) < 0.5 {
            self.change_image(replace);
            return;
        }
        let edit = |change| Edit::EditPageImage {
            page,
            index,
            change,
        };
        let edit = Edit::Batch {
            label: "Replace Picture".into(),
            edits: vec![
                edit(replace),
                edit(ImageEdit::Transform(pictures::rect_to_rect(
                    item.user, user,
                ))),
            ],
        };
        self.apply_object_edit(edit, vec![(item, rect)]);
    }

    /// How solid the selected picture is drawn: 0 (not at all) to 1.
    pub fn set_picture_opacity(&self, opacity: f64) {
        self.change_image(ImageEdit::SetOpacity(opacity.clamp(0.0, 1.0)));
    }

    /// The one selected picture as a file: the usual ending of its name, and its bytes.
    pub fn picture_file(&self) -> Option<(&'static str, Vec<u8>)> {
        let items = self.chosen_items();
        let [item] = items.as_slice() else {
            return None;
        };
        let page = self.objects.page.get();
        let index = self.image_index(page, item)?;
        match self.with_session(|d| d.page_image_copy_file(page, index))? {
            Ok(file) => Some(file),
            Err(e) => {
                self.report(&format!("This picture cannot be taken out: {e}"));
                None
            }
        }
    }

    /// Puts the selected picture on the clipboard, for other programs.
    pub fn copy_picture(&self) {
        let items = self.chosen_items();
        let [item] = items.as_slice() else { return };
        let page = self.objects.page.get();
        let Some(index) = self.image_index(page, item) else {
            return;
        };
        if self.put_picture_on_clipboard(page, index) {
            self.notify("Picture copied");
        }
    }

    /// Puts picture `index` of page `page` on the system clipboard as a picture, for other
    /// programs. Gives whether it could be (otherwise why is said).
    pub(super) fn put_picture_on_clipboard(&self, page: usize, index: usize) -> bool {
        match self.with_session(|d| d.page_image_rgba(page, index)) {
            Some(Ok((w, h, pixels))) => {
                let texture = gdk::MemoryTexture::new(
                    w as i32,
                    h as i32,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned(pixels),
                    w as usize * 4,
                );
                self.cursor_layer.clipboard().set_texture(&texture);
                true
            }
            Some(Err(e)) => {
                self.report(&e);
                false
            }
            None => false,
        }
    }

    /// Opens the selected picture in a program of the user's choice, and takes over each
    /// version that is saved there.
    pub fn edit_picture_outside(&self, window: &adw::ApplicationWindow) {
        let Some((ending, bytes)) = self.picture_file() else {
            return;
        };
        let folder = glib::user_cache_dir().join("redsnout-editor");
        forget_old_pictures(&folder);
        let stamp = glib::real_time();
        let path = folder.join(format!("picture-{stamp}.{ending}"));
        if let Err(e) =
            std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, &bytes))
        {
            self.report(&format!("The picture could not be written to a file: {e}"));
            return;
        }
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&path)));
        launcher.set_always_ask(true);
        launcher.set_writable(true);
        self.outside.replace(Some(Outside {
            changed: modified(&path),
            path,
            page: self.objects.page.get(),
            bytes,
        }));
        let me = self.me.clone();
        launcher.launch(Some(window), None::<&gio::Cancellable>, move |result| {
            let Some(view) = me.upgrade() else { return };
            match result {
                Ok(()) => view.watch_outside(),
                Err(e) => {
                    view.outside.replace(None);
                    if !e.matches(gtk::DialogError::Dismissed) {
                        view.report(&format!("No program opened the picture: {e}"));
                    }
                }
            }
        });
    }

    fn watch_outside(&self) {
        let me = self.me.clone();
        let Some(watched) = self.outside.borrow().as_ref().map(|o| o.path.clone()) else {
            return;
        };
        glib::timeout_add_local(LOOK_EVERY, move || match me.upgrade() {
            Some(view) if view.take_outside(&watched) => glib::ControlFlow::Continue,
            _ => glib::ControlFlow::Break,
        });
    }

    /// Looks whether the other program saved the picture. Gives whether to go on looking.
    fn take_outside(&self, watched: &Path) -> bool {
        let (page, old) = {
            let mut guard = self.outside.borrow_mut();
            let Some(o) = guard.as_mut().filter(|o| o.path == watched) else {
                return false;
            };
            let now = modified(&o.path);
            if now.is_none() || now == o.changed {
                return true;
            }
            // A program may still be writing: the file is taken once it stands still.
            if now
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < LOOK_EVERY)
            {
                return true;
            }
            o.changed = now;
            (o.page, o.bytes.clone())
        };
        let Ok(bytes) = std::fs::read(watched) else {
            return true;
        };
        if bytes == old || pdfcraft_engine::image_dimensions(&bytes).is_none() {
            return true;
        }
        let picture = |d: &pdfcraft_engine::Document, wanted: &[u8]| {
            (0..d.page_images(page).len()).find(|&i| {
                d.page_image_copy_file(page, i)
                    .is_ok_and(|(_, b)| b == wanted)
            })
        };
        let Some(index) = self.with_session(|d| picture(d, &old)).flatten() else {
            self.outside.replace(None);
            self.report("The picture changed outside is no longer on its page.");
            return false;
        };
        self.stop_editing();
        self.drop_objects();
        let change = ImageEdit::Replace {
            name: watched
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            bytes: Arc::new(bytes),
        };
        let edit = Edit::EditPageImage {
            page,
            index,
            change,
        };
        if !self.apply_pictures_edit(&[page], edit) {
            return true;
        }
        // The engine may store it in its own way: it is known by that from now on.
        let stored = self
            .with_session(|d| d.page_image_copy_file(page, index).ok())
            .flatten();
        if let (Some(o), Some((_, stored))) = (self.outside.borrow_mut().as_mut(), stored) {
            o.bytes = stored;
        }
        self.notify("Picture updated from the other program");
        true
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Takes away the pictures written to `folder` for other programs more than a day ago.
fn forget_old_pictures(folder: &Path) {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with("picture-");
        let old = modified(&entry.path())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > DAY);
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
