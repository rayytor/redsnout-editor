//! Covers for the library: page 1 of a PDF, drawn by the engine.

use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, glib};
use pdfcraft_engine::Session;
use pdfcraft_render::{OpenError, RenderRequest, RenderedPage};

/// How long the engine may take for one cover before it is given up on.
const TIMEOUT: Duration = Duration::from_secs(60);

/// What the engine made of a document for the library.
pub struct Drawn {
    /// The drawn page; `None` when only the title was asked for.
    pub page: Option<RenderedPage>,
    /// The title the PDF carries, tidied.
    pub title: Option<String>,
    /// The size in points of the page that was drawn (for the preview card, which needs the
    /// page's shape before it has drawn the page itself).
    pub shape: Option<(f32, f32)>,
    /// The size in points of every page (the preview card shows the page the document was
    /// left on, and opens straight to that page's shape).
    pub sizes: Vec<(f32, f32)>,
}

/// Why a cover could not be made.
#[derive(Debug)]
pub enum Failure {
    /// The document asks for a password that is not known (yet).
    Locked,
    Other(String),
}

impl From<String> for Failure {
    fn from(text: String) -> Failure {
        Failure::Other(text)
    }
}

/// Opens a PDF (with `password` if it has one) and draws its page `page` (counted from 0; a
/// page that is not there gives the first), `width` pixels wide, or with `page` as `None`
/// draws nothing and only reads the title. Meant for a background thread: it waits until the
/// engine has finished. Prints how long it took.
pub fn draw(
    name: &str,
    bytes: Vec<u8>,
    width: u32,
    page: Option<usize>,
    password: Option<&str>,
) -> Result<Drawn, Failure> {
    let started = Instant::now();
    let mut session = Session::new();
    let id = match session.open(name, None, Arc::new(bytes), password) {
        Ok(id) => id,
        Err(OpenError::NeedsPassword | OpenError::WrongPassword) => return Err(Failure::Locked),
        Err(e) => return Err(Failure::Other(e.to_string())),
    };
    let doc = session
        .get(id)
        .ok_or_else(|| "the engine lost the document".to_string())?;
    let title = crate::props::clean(&doc.info.title);
    let sizes = doc.info.pages.iter().map(|p| (p.width, p.height)).collect();
    let Some(wanted) = page else {
        return Ok(Drawn {
            page: None,
            title,
            shape: None,
            sizes,
        });
    };
    let first = doc
        .info
        .pages
        .first()
        .ok_or_else(|| "the document has no pages".to_string())?;
    let index = if wanted < doc.info.pages.len() {
        wanted
    } else {
        0
    };
    let shape = doc.info.pages.get(index).unwrap_or(first);
    let scale = width as f32 / shape.width.max(1.0);
    doc.renderer.set_queue(vec![RenderRequest {
        page: index,
        scale,
        ..Default::default()
    }]);
    let result = loop {
        if let Some(result) = doc.renderer.try_recv() {
            break result;
        }
        if started.elapsed() > TIMEOUT {
            return Err("the cover took too long".to_string().into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    eprintln!(
        "redsnout-editor: cover of {name}: {} ms",
        started.elapsed().as_millis()
    );
    match result.error {
        Some(error) => Err(error.into()),
        None => Ok(Drawn {
            page: Some(result),
            title,
            shape: Some((shape.width, shape.height)),
            sizes,
        }),
    }
}

/// The part of a drawn page that is shown as the cover: a page wider than it is tall is
/// taken for a book's back and front printed side by side, and only its right half (the
/// front) is kept. Returns the width, height and premultiplied RGBA bytes.
pub fn front(width: usize, height: usize, rgba: &[u8]) -> (usize, usize, Vec<u8>) {
    if width <= height {
        return (width, height, rgba.to_vec());
    }
    let start = width / 2;
    let kept = width - start;
    let mut out = Vec::with_capacity(kept * height * 4);
    for row in rgba.chunks_exact(width * 4).take(height) {
        out.extend_from_slice(&row[start * 4..]);
    }
    (kept, height, out)
}

/// The picture of a drawn cover, ready to show. Must run on the main thread.
pub fn texture(page: RenderedPage) -> gdk::MemoryTexture {
    let (width, height, rgba) = front(
        page.width as usize,
        page.height as usize,
        page.rgba.as_ref(),
    );
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &bytes,
        width * 4,
    )
}

/// A cover on the screen. Until the cover is drawn it shows an icon. The picture fills the
/// frame edge to edge (a little is cut off where the shapes differ).
pub struct View {
    /// The cover itself; takes overlays such as the remove badge.
    pub frame: gtk::Overlay,
    picture: gtk::Picture,
    placeholder: gtk::Image,
}

impl View {
    fn build(icon: &str) -> View {
        let placeholder = gtk::Image::builder()
            .icon_name(icon)
            .pixel_size(40)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let picture = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Cover)
            .visible(false)
            .build();
        let frame = gtk::Overlay::builder()
            .child(&placeholder)
            .overflow(gtk::Overflow::Hidden)
            .build();
        frame.add_overlay(&picture);
        View {
            frame,
            picture,
            placeholder,
        }
    }

    /// A cover of always the same size, `room`, whatever the page's shape, with the stock
    /// card look.
    pub fn new((width, height): (i32, i32), icon: &str) -> View {
        let view = Self::build(icon);
        view.frame.set_width_request(width);
        view.frame.set_height_request(height);
        view.frame.set_halign(gtk::Align::Start);
        view.frame.set_valign(gtk::Align::Start);
        view.frame.add_css_class("card");
        view
    }

    /// Makes the cover `width` x `height` pixels.
    pub fn resize(&self, (width, height): (i32, i32)) {
        self.frame.set_width_request(width);
        self.frame.set_height_request(height);
    }

    pub fn set(&self, paintable: Option<&gdk::Paintable>) {
        self.picture.set_paintable(paintable);
        self.picture.set_visible(paintable.is_some());
        self.placeholder.set_visible(paintable.is_none());
    }

    /// The icon shown while there is no picture.
    pub fn set_icon(&self, icon: &str) {
        self.placeholder.set_icon_name(Some(icon));
    }

    pub fn paintable(&self) -> Option<gdk::Paintable> {
        self.picture.paintable()
    }
}

#[cfg(test)]
mod tests {
    use super::front;

    #[test]
    fn a_wide_page_shows_its_right_half() {
        // 4 x 1 pixels, each one byte value repeated four times.
        let rgba: Vec<u8> = [1u8, 2, 3, 4].iter().flat_map(|&v| [v; 4]).collect();
        let (w, h, out) = front(4, 1, &rgba);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, [[3u8; 4], [4u8; 4]].concat());
        // An odd width keeps the larger right part.
        let rgba: Vec<u8> = [1u8, 2, 3].iter().flat_map(|&v| [v; 4]).collect();
        assert_eq!(front(3, 1, &rgba).0, 2);
    }

    #[test]
    fn a_tall_page_is_kept_whole() {
        let rgba = vec![7u8; 2 * 3 * 4];
        assert_eq!(front(2, 3, &rgba), (2, 3, rgba.clone()));
    }
}
