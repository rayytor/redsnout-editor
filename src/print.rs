//! Printing through GTK's own print dialog: each page is drawn by the same renderer as the
//! page view, at the printer's resolution, and fitted inside the paper's printable area.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use pdfcraft_render::{PRINT_TAG, PageRenderer, RenderConfig, RenderRequest};

use crate::pages::PageView;

/// The most dots per inch a page is drawn with: finer drawing only makes the job larger.
const MAX_DPI: f64 = 300.0;

/// What is printed (see [`PageView::print_source`]).
pub struct Source {
    pub bytes: Arc<Vec<u8>>,
    pub config: RenderConfig,
    pub name: String,
    /// Each page's width and height in points, as shown.
    pub sizes: Vec<(f64, f64)>,
}

/// Opens GTK's print dialog for the document in `view`; problems are shown with `tell`.
pub fn print(window: &impl IsA<gtk::Window>, view: &Rc<PageView>, tell: Rc<dyn Fn(&str)>) {
    let source = match view.print_source() {
        Ok(source) => source,
        Err(message) => {
            tell(&message);
            return;
        }
    };
    let pages = source.sizes.len();
    if pages == 0 {
        return;
    }
    let sizes = Rc::new(source.sizes);
    let config = RenderConfig {
        // Printing is not viewing: the print's own layer states, no installed stand-in fonts.
        for_print: true,
        system_fonts: false,
        ..source.config
    };
    let renderer = Rc::new(RefCell::new(PageRenderer::new(source.bytes, config)));

    let operation = gtk::PrintOperation::new();
    operation.set_n_pages(i32::try_from(pages).unwrap_or(i32::MAX));
    operation.set_job_name(&source.name);
    operation.set_unit(gtk::Unit::Points);
    operation.set_allow_async(true);
    // A page wider than it is tall goes on paper turned sideways.
    let shapes = sizes.clone();
    operation.connect_request_page_setup(move |_, _, page, setup| {
        let Some(&(width, height)) = usize::try_from(page).ok().and_then(|p| shapes.get(p)) else {
            return;
        };
        setup.set_orientation(if width > height {
            gtk::PageOrientation::Landscape
        } else {
            gtk::PageOrientation::Portrait
        });
    });
    let failed = tell.clone();
    operation.connect_draw_page(move |_, context, page| {
        let Some(page) = usize::try_from(page).ok() else {
            return;
        };
        let Some(&(width, height)) = sizes.get(page) else {
            return;
        };
        if let Err(message) = draw_page(&mut renderer.borrow_mut(), context, page, width, height) {
            failed(&format!(
                "Page {} could not be printed: {message}",
                page + 1
            ));
        }
    });
    operation.connect_done(move |operation, result| {
        if result == gtk::PrintOperationResult::Error {
            let why = operation
                .error()
                .map_or_else(|| "unknown error".to_owned(), |e| e.to_string());
            tell(&format!("The document could not be printed: {why}"));
        }
    });
    if let Err(e) = operation.run(gtk::PrintOperationAction::PrintDialog, Some(window)) {
        eprintln!("redsnout-editor: printing failed: {e}");
    }
}

/// Draws page `page` (`width` by `height` points) fitted and centred in `context`'s printable
/// area.
fn draw_page(
    renderer: &mut PageRenderer,
    context: &gtk::PrintContext,
    page: usize,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let (room_w, room_h) = (context.width(), context.height());
    if width <= 0.0 || height <= 0.0 || room_w <= 0.0 || room_h <= 0.0 {
        return Err("the page has no size".to_owned());
    }
    let fit = (room_w / width).min(room_h / height);
    let dpi = context.dpi_x().clamp(72.0, MAX_DPI);
    let wanted = (fit * dpi / 72.0) as f32;
    let scale = pdfcraft_render::effective_scale(width as f32, height as f32, wanted);
    let drawn = renderer.render(RenderRequest {
        page,
        scale,
        tag: PRINT_TAG,
        ..Default::default()
    });
    if let Some(error) = drawn.error {
        return Err(error);
    }
    let (w, h) = (drawn.width, drawn.height);
    let stride = gtk::cairo::Format::ARgb32
        .stride_for_width(w)
        .map_err(|e| e.to_string())?;
    // Cairo's pixels are premultiplied like the renderer's, in blue, green, red, alpha order.
    let row = usize::try_from(stride).map_err(|e| e.to_string())?;
    let mut data = vec![0u8; row * h as usize];
    for (y, line) in drawn.rgba.chunks_exact(w as usize * 4).enumerate() {
        for (x, px) in line.as_chunks::<4>().0.iter().enumerate() {
            let at = y * row + x * 4;
            data[at..at + 4].copy_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    let surface = gtk::cairo::ImageSurface::create_for_data(
        data,
        gtk::cairo::Format::ARgb32,
        w as i32,
        h as i32,
        stride,
    )
    .map_err(|e| e.to_string())?;
    let cr = context.cairo_context();
    let (shown_w, shown_h) = (width * fit, height * fit);
    cr.save().map_err(|e| e.to_string())?;
    cr.translate((room_w - shown_w) / 2.0, (room_h - shown_h) / 2.0);
    cr.scale(shown_w / f64::from(w), shown_h / f64::from(h));
    cr.set_source_surface(&surface, 0.0, 0.0)
        .map_err(|e| e.to_string())?;
    cr.paint().map_err(|e| e.to_string())?;
    cr.restore().map_err(|e| e.to_string())?;
    Ok(())
}
