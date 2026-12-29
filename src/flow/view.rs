//! The page area of the new-document editor (trial): draws the pages, and turns keys, the mouse
//! and the clipboard into calls of [`Editor`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use wordcraft_doc::Pos;
use wordcraft_render::{RenderOptions, render_page};

use super::{Editor, Move};
use crate::trace;

/// Screen pixels to a point at 100%.
const PER_POINT: f32 = 96.0 / 72.0;
/// Space around and between the pages, in pixels.
const GAP: f32 = 24.0;
/// How long the caret is on, then off.
const BLINK: Duration = Duration::from_millis(600);
/// The pointer has to go this far, in pixels, before a press becomes a drag.
const DRAG_START: f64 = 4.0;
/// A drag this close to the window's edge scrolls.
const SCROLL_EDGE: f64 = 24.0;

/// How formatted text is marked on the clipboard.
const HTML: &str = "text/html";

/// GNOME's blue over the page's white.
const SELECTION: gdk::RGBA = gdk::RGBA::new(0.208, 0.518, 0.894, 0.3);

/// A press of the mouse that is still held down.
struct Press {
    start: (f64, f64),
    /// Where the pointer is now.
    now: (f64, f64),
    dragging: bool,
}

mod imp {
    use super::*;

    pub struct Canvas {
        pub editor: RefCell<Editor>,
        /// The pages' pictures by page number, with the sharpness they were drawn at.
        pub pictures: RefCell<Vec<Option<(i32, gdk::Texture)>>>,
        pub caret_shown: Cell<bool>,
        /// When the change was made that is not on the screen yet (for the timing log).
        pub changed: Cell<Option<Instant>>,
    }

    impl Default for Canvas {
        fn default() -> Self {
            Self {
                editor: RefCell::new(Editor::new()),
                pictures: RefCell::default(),
                caret_shown: Cell::new(true),
                changed: Cell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "RedsnoutFlowCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_accessible_role(gtk::AccessibleRole::TextBox);
        }
    }

    impl ObjectImpl for Canvas {}

    impl WidgetImpl for Canvas {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let editor = self.editor.borrow();
            let pages = &editor.pages().pages;
            let size = if orientation == gtk::Orientation::Horizontal {
                pages.iter().map(|p| p.w).fold(0.0, f32::max) * PER_POINT + 2.0 * GAP
            } else {
                GAP + pages.iter().map(|p| p.h * PER_POINT + GAP).sum::<f32>()
            };
            let size = size.ceil() as i32;
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let editor = self.editor.borrow();
            let layout = editor.pages();
            let sharpness = widget.scale_factor();
            let visible = widget.visible_part();
            let mut pictures = self.pictures.borrow_mut();
            pictures.resize(layout.pages.len(), None);

            for (i, page) in layout.pages.iter().enumerate() {
                let area = widget.page_area(i);
                if area.y() > visible.1 || area.y() + area.height() < visible.0 {
                    // Pages out of sight keep no picture.
                    pictures[i] = None;
                    continue;
                }
                if pictures[i].as_ref().is_none_or(|(s, _)| *s != sharpness) {
                    let _timed = trace::timed("drawing a page");
                    let options = RenderOptions::default();
                    let scale = PER_POINT * sharpness as f32;
                    let drawn = render_page(editor.doc(), page, scale, &options);
                    let row = drawn.width as usize * 4;
                    let texture = gdk::MemoryTexture::new(
                        drawn.width as i32,
                        drawn.height as i32,
                        gdk::MemoryFormat::R8g8b8a8Premultiplied,
                        &glib::Bytes::from_owned(drawn.pixels),
                        row,
                    );
                    pictures[i] = Some((sharpness, texture.upcast()));
                }
                if let Some((_, texture)) = &pictures[i] {
                    let edge = gtk::gsk::RoundedRect::from_rect(area, 0.0);
                    let shade = gdk::RGBA::new(0.0, 0.0, 0.0, 0.25);
                    snapshot.append_outset_shadow(&edge, &shade, 0.0, 1.0, 0.0, 4.0);
                    snapshot.append_texture(texture, &area);
                }
            }

            let selection = editor.selection();
            if selection.is_empty() {
                if self.caret_shown.get()
                    && widget.has_focus()
                    && let Some(place) = widget.caret_area()
                {
                    snapshot.append_color(&gdk::RGBA::BLACK, &place);
                }
            } else {
                let (a, b) = selection.ordered();
                for (page, r) in layout.selection_rects(editor.doc(), &a, &b, 0) {
                    let place = widget.on_screen(page, r.x, r.y, r.w, r.h);
                    if place.y() <= visible.1 && place.y() + place.height() >= visible.0 {
                        snapshot.append_color(&SELECTION, &place);
                    }
                }
            }
            if let Some(changed) = self.changed.take() {
                let took = changed.elapsed().as_secs_f64() * 1000.0;
                let pages = layout.pages.len();
                trace::note(&format!("change drawn after {took:.1} ms, {pages} pages"));
            }
        }
    }
}

glib::wrapper! {
    pub struct Canvas(ObjectSubclass<imp::Canvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Canvas {
    fn new() -> Self {
        glib::Object::builder()
            .property("focusable", true)
            .property("cursor", gdk::Cursor::from_name("text", None))
            .build()
    }

    fn scroll(&self) -> Option<gtk::Adjustment> {
        self.ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .map(|s| s.vadjustment())
    }

    /// The heights between which the canvas is in sight.
    fn visible_part(&self) -> (f32, f32) {
        self.scroll().map_or((0.0, self.height() as f32), |a| {
            (a.value() as f32, (a.value() + a.page_size()) as f32)
        })
    }

    /// Where a page lies on the canvas.
    fn page_area(&self, page: usize) -> graphene::Rect {
        let editor = self.imp().editor.borrow();
        let pages = &editor.pages().pages;
        let above: f32 = pages.iter().take(page).map(|p| p.h * PER_POINT + GAP).sum();
        let (w, h) = pages.get(page).map_or((0.0, 0.0), |p| (p.w, p.h));
        let (w, h) = (w * PER_POINT, h * PER_POINT);
        // On whole pixels, so that the page's picture stays sharp.
        let left = ((self.width() as f32 - w) / 2.0).max(GAP).round();
        graphene::Rect::new(left, (GAP + above).round(), w.round(), h.round())
    }

    /// An area of a page, in points, on the canvas.
    fn on_screen(&self, page: usize, x: f32, y: f32, w: f32, h: f32) -> graphene::Rect {
        let area = self.page_area(page);
        graphene::Rect::new(
            area.x() + x * PER_POINT,
            area.y() + y * PER_POINT,
            w * PER_POINT,
            h * PER_POINT,
        )
    }

    fn caret_area(&self) -> Option<graphene::Rect> {
        let editor = self.imp().editor.borrow();
        let caret = editor.pages().caret(&editor.selection().focus)?;
        let r = self.on_screen(caret.page, caret.x, caret.top, 0.0, caret.height);
        Some(graphene::Rect::new(
            r.x().round(),
            r.y().round(),
            1.0,
            r.height().round(),
        ))
    }

    /// The place in the text nearest a point of the canvas.
    fn place_at(&self, (x, y): (f64, f64)) -> Option<Pos> {
        let editor = self.imp().editor.borrow();
        let last = editor.pages().pages.len().checked_sub(1)?;
        // The page the point is on, or the one above when it is between two.
        let page = (0..=last)
            .rev()
            .find(|&i| f64::from(self.page_area(i).y()) <= y)
            .unwrap_or(0);
        let area = self.page_area(page);
        editor.place_at(
            page,
            (x as f32 - area.x()) / PER_POINT,
            (y as f32 - area.y()) / PER_POINT,
        )
    }
}

/// The formatted text on the clipboard.
async fn read_html(clipboard: &gdk::Clipboard) -> Option<glib::Bytes> {
    let read = clipboard.read_future(&[HTML], glib::Priority::DEFAULT);
    let (stream, _) = read.await.ok()?;
    let out = gio::MemoryOutputStream::new_resizable();
    let flags =
        gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
    out.splice_future(&stream, flags, glib::Priority::DEFAULT)
        .await
        .ok()?;
    Some(out.steal_as_bytes())
}

/// The page area with its scroll bars.
pub struct FlowView {
    scroller: gtk::ScrolledWindow,
    canvas: Canvas,
    im: gtk::IMMulticontext,
    press: RefCell<Option<Press>>,
    /// Told when something could not be done.
    on_error: Box<dyn Fn(&str)>,
}

impl FlowView {
    pub fn new(on_error: impl Fn(&str) + 'static) -> Rc<Self> {
        let canvas = Canvas::new();
        canvas.update_property(&[gtk::accessible::Property::Label("Document")]);
        let viewport = gtk::Viewport::builder()
            .child(&canvas)
            // Focusing the canvas must not scroll to its top.
            .scroll_to_focus(false)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .child(&viewport)
            .hexpand(true)
            .vexpand(true)
            .build();
        let me = Rc::new(Self {
            scroller,
            canvas,
            im: gtk::IMMulticontext::new(),
            press: RefCell::default(),
            on_error: Box::new(on_error),
        });
        me.connect_keys();
        me.connect_mouse();
        me.connect_caret();
        me
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroller
    }

    pub fn grab_focus(&self) {
        self.canvas.grab_focus();
    }

    // What the user does.

    /// Changes the text with `f`, then shows the result.
    fn edit(&self, f: impl FnOnce(&mut Editor) -> Result<(), String>) {
        self.canvas.imp().changed.set(Some(Instant::now()));
        let result = {
            let _timed = trace::timed("changing and laying out the text");
            f(&mut self.canvas.imp().editor.borrow_mut())
        };
        if let Err(e) = result {
            (self.on_error)(&e);
        }
        self.canvas.imp().pictures.borrow_mut().clear();
        self.canvas.queue_resize();
        self.show_caret();
    }

    /// Moves the caret or the selection with `f`; the pages stay as they are.
    fn go(&self, f: impl FnOnce(&mut Editor)) {
        f(&mut self.canvas.imp().editor.borrow_mut());
        self.show_caret();
    }

    /// Shows the caret at once, scrolls to it, and tells the input method where it is.
    fn show_caret(&self) {
        self.canvas.imp().caret_shown.set(true);
        self.canvas.queue_draw();
        let Some(place) = self.canvas.caret_area() else {
            return;
        };
        self.im.set_cursor_location(&gdk::Rectangle::new(
            place.x() as i32,
            place.y() as i32,
            1,
            place.height() as i32,
        ));
        let scroll = self.scroller.vadjustment();
        // Before the window is on the screen there is nothing to scroll.
        if scroll.page_size() <= 0.0 {
            return;
        }
        // The canvas gets its new height with the next frame; before that the scroll bar does
        // not reach a new page.
        let needed = f64::from(self.canvas.measure(gtk::Orientation::Vertical, -1).0);
        if scroll.upper() < needed {
            scroll.set_upper(needed);
        }
        let margin = f64::from(GAP);
        // On the first line the page's upper margin is shown as well.
        let first = self.canvas.on_screen(0, 0.0, super::MARGIN, 0.0, 0.0).y();
        let top = if place.y() <= first + place.height() / 2.0 {
            0.0
        } else {
            f64::from(place.y()) - margin
        };
        let bottom = f64::from(place.y() + place.height()) + margin;
        scroll.clamp_page(top, bottom);
    }

    fn copy(&self) -> bool {
        let text = self.canvas.imp().editor.borrow_mut().copy();
        if let Some(text) = &text {
            self.canvas.clipboard().set_text(text);
        }
        text.is_some()
    }

    fn paste(self: &Rc<Self>) {
        let me = Rc::downgrade(self);
        let clipboard = self.canvas.clipboard();
        glib::spawn_future_local(async move {
            if clipboard.formats().contain_mime_type(HTML)
                && let Some(html) = read_html(&clipboard).await
                && let Some(me) = me.upgrade()
            {
                let mut pasted = false;
                me.edit(|e| {
                    pasted = e.paste_html(&html)?;
                    Ok(())
                });
                if pasted {
                    return;
                }
            }
            let text = clipboard.read_text_future().await;
            let Some(me) = me.upgrade() else { return };
            match text {
                Ok(Some(text)) => me.edit(|e| e.paste(&text)),
                Ok(None) => {}
                Err(_) => (me.on_error)("There is no text to paste"),
            }
        });
    }

    fn connect_keys(self: &Rc<Self>) {
        self.im.set_client_widget(Some(&self.canvas));
        // The input method shows unfinished letters itself.
        self.im.set_use_preedit(false);
        let me = Rc::downgrade(self);
        self.im.connect_commit(move |_, text| {
            if let Some(me) = me.upgrade() {
                me.edit(|e| e.commit_text(text));
            }
        });

        let keys = gtk::EventControllerKey::new();
        keys.set_im_context(Some(&self.im));
        let me = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| match me.upgrade() {
            Some(me) if me.key(key, state) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        self.canvas.add_controller(keys);
    }

    /// A key that is not a letter; gives whether it did something.
    fn key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> bool {
        let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        if state.contains(gdk::ModifierType::ALT_MASK) {
            return false;
        }
        let to = match key {
            gdk::Key::Left | gdk::Key::KP_Left if ctrl => Some(Move::WordLeft),
            gdk::Key::Right | gdk::Key::KP_Right if ctrl => Some(Move::WordRight),
            gdk::Key::Home | gdk::Key::KP_Home if ctrl => Some(Move::DocStart),
            gdk::Key::End | gdk::Key::KP_End if ctrl => Some(Move::DocEnd),
            gdk::Key::Left | gdk::Key::KP_Left => Some(Move::Left),
            gdk::Key::Right | gdk::Key::KP_Right => Some(Move::Right),
            gdk::Key::Up | gdk::Key::KP_Up => Some(Move::Up),
            gdk::Key::Down | gdk::Key::KP_Down => Some(Move::Down),
            gdk::Key::Home | gdk::Key::KP_Home => Some(Move::LineStart),
            gdk::Key::End | gdk::Key::KP_End => Some(Move::LineEnd),
            _ => None,
        };
        if let Some(to) = to {
            self.go(|e| e.move_caret(to, shift));
            return true;
        }
        match key {
            gdk::Key::Page_Up | gdk::Key::KP_Page_Up => self.page_move(-1.0, shift),
            gdk::Key::Page_Down | gdk::Key::KP_Page_Down => self.page_move(1.0, shift),
            gdk::Key::BackSpace => self.edit(|e| e.backspace(ctrl)),
            gdk::Key::Delete | gdk::Key::KP_Delete => self.edit(|e| e.delete_forward(ctrl)),
            gdk::Key::Return | gdk::Key::KP_Enter if shift => self.edit(|e| e.type_text("\n")),
            gdk::Key::Return | gdk::Key::KP_Enter => self.edit(Editor::new_paragraph),
            gdk::Key::Tab if !ctrl => self.edit(|e| e.type_text("\t")),
            _ if ctrl => match (key.to_lower(), shift) {
                (gdk::Key::a, false) => self.go(Editor::select_all),
                (gdk::Key::c, false) => {
                    self.copy();
                }
                (gdk::Key::x, false) => {
                    if self.copy() {
                        self.edit(Editor::delete_selection);
                    }
                }
                (gdk::Key::v, false) => self.paste(),
                (gdk::Key::b, false) => self.edit(Editor::toggle_bold),
                (gdk::Key::i, false) => self.edit(Editor::toggle_italic),
                (gdk::Key::z, false) => self.edit(|e| {
                    e.undo();
                    Ok(())
                }),
                (gdk::Key::z, true) | (gdk::Key::y, false) => self.edit(|e| {
                    e.redo();
                    Ok(())
                }),
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    /// Page Up and Page Down: the caret goes as far as the window is high.
    fn page_move(&self, direction: f64, extend: bool) {
        let Some(caret) = self.canvas.caret_area() else {
            return;
        };
        let far = (self.scroller.vadjustment().page_size() - 2.0 * f64::from(GAP)).max(1.0);
        let y = f64::from(caret.y() + caret.height() / 2.0) + direction * far;
        let bottom = f64::from(self.canvas.height());
        let point = (f64::from(caret.x()), y.clamp(0.0, bottom));
        if let Some(pos) = self.canvas.place_at(point) {
            self.go(|e| e.go_to(pos, extend));
        }
    }

    fn connect_mouse(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        let me = Rc::downgrade(self);
        click.connect_pressed(move |click, times, x, y| {
            let Some(me) = me.upgrade() else { return };
            me.canvas.grab_focus();
            let extend = click
                .current_event_state()
                .contains(gdk::ModifierType::SHIFT_MASK);
            if let Some(pos) = me.canvas.place_at((x, y)) {
                me.go(|e| e.click(pos, times, extend));
            }
            me.press.replace(Some(Press {
                start: (x, y),
                now: (x, y),
                dragging: false,
            }));
            me.scroll_while_dragging();
        });
        let me = Rc::downgrade(self);
        let end = move || {
            if let Some(me) = me.upgrade() {
                me.press.replace(None);
            }
        };
        let ended = end.clone();
        click.connect_released(move |_, _, _, _| ended());
        click.connect_cancel(move |_, _| end());
        self.canvas.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let me = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            let Some(me) = me.upgrade() else { return };
            {
                let mut press = me.press.borrow_mut();
                let Some(press) = press.as_mut() else { return };
                press.now = (x, y);
                let far = (x - press.start.0).hypot(y - press.start.1);
                press.dragging |= far > DRAG_START;
                if !press.dragging {
                    return;
                }
            }
            me.drag_to((x, y));
        });
        self.canvas.add_controller(motion);
    }

    /// Grows the selection to a point of the canvas; the window does not jump to it.
    fn drag_to(&self, point: (f64, f64)) {
        if let Some(pos) = self.canvas.place_at(point) {
            self.canvas.imp().editor.borrow_mut().go_to(pos, true);
            self.canvas.queue_draw();
        }
    }

    /// While the button is held near the window's upper or lower edge, the pages scroll and the
    /// selection grows with them.
    fn scroll_while_dragging(self: &Rc<Self>) {
        let me = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let Some(me) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let point = {
                let mut press = me.press.borrow_mut();
                let Some(press) = press.as_mut() else {
                    return glib::ControlFlow::Break;
                };
                if !press.dragging {
                    return glib::ControlFlow::Continue;
                }
                let scroll = me.scroller.vadjustment();
                let (old, y) = (scroll.value(), press.now.1);
                let over = (y - (old + scroll.page_size() - SCROLL_EDGE)).max(0.0);
                let under = (old + SCROLL_EDGE - y).max(0.0);
                if over == 0.0 && under == 0.0 {
                    return glib::ControlFlow::Continue;
                }
                scroll.set_value(old + (over - under) / 2.0);
                // The pointer stands still in the window, so it moves over the canvas.
                press.now.1 += scroll.value() - old;
                press.now
            };
            me.drag_to(point);
            glib::ControlFlow::Continue
        });
    }

    fn connect_caret(self: &Rc<Self>) {
        let focus = gtk::EventControllerFocus::new();
        let me = Rc::downgrade(self);
        focus.connect_enter(move |_| {
            if let Some(me) = me.upgrade() {
                me.im.focus_in();
                me.show_caret();
            }
        });
        let me = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(me) = me.upgrade() {
                me.im.focus_out();
                me.canvas.queue_draw();
            }
        });
        self.canvas.add_controller(focus);

        let me = Rc::downgrade(self);
        glib::timeout_add_local(BLINK, move || {
            let Some(me) = me.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let shown = &me.canvas.imp().caret_shown;
            shown.set(!shown.get());
            me.canvas.queue_draw();
            glib::ControlFlow::Continue
        });

        // Pages that come into sight are drawn then.
        let canvas = self.canvas.downgrade();
        self.scroller.vadjustment().connect_value_changed(move |_| {
            if let Some(canvas) = canvas.upgrade() {
                canvas.queue_draw();
            }
        });
    }
}
