//! Drives the page view from a script, for timing it (see `crate::trace`): the steps call the
//! same functions a real click, drag or key does. Used only when the environment variable
//! `REDSNOUT_DRIVE` names a script file; each line is one step:
//!
//! ```text
//! wait MS                              do nothing for MS milliseconds
//! goto PAGE                            go to a page (counted from 1)
//! zoom FACTOR                          zoom to FACTOR (1 is 100 %)
//! click PAGE X Y                       click at (X, Y) points on the page, y down
//! dclick PAGE X Y                      double click
//! drag PAGE X1 Y1 X2 Y2 STEPS MS       press, move in STEPS steps MS apart, let go
//! type MS TEXT                         type TEXT, one letter every MS milliseconds
//! key NAME TIMES MS                    press a key (GDK name, e.g. BackSpace) TIMES times;
//!                                      `shift+NAME` presses it with Shift held,
//!                                      `ctrl+NAME` with Ctrl (`ctrl+shift+Down`)
//! size PT                              set the selection's size to PT points
//! picture FILE                         add a picture
//! paste FILE                           paste the text of FILE at the caret, as Ctrl+V does
//! dragpic DX DY STEPS MS               drag the selected picture by (DX, DY) points
//! wrap front|below|around              how the selected picture sits with the text
//! bold                                 make the selection bold
//! selectall                            select everything (Ctrl+A)
//! undo                                 take back the last change
//! where                                print where the caret is, and its paragraph's text
//! organize                             open (or close) the Organize Pages view
//! select PAGES                         select pages there (counted from 1), e.g. `select 2 5`
//! reverse                              reverse the selected pages (all if fewer than two)
//! swap                                 swap the two selected pages
//! interleave PATH [reverse]            weave in the pages of the PDF at PATH
//! replace PATH                         put PATH's first pages in place of the selected ones
//! split N FOLDER                       write files of N pages each into FOLDER
//! pagesize W H [noscale]               give the selected pages (all if none) the size W x H mm,
//!                                      as seen; `noscale` leaves the content as it is
//! crop L T R B                         cut these margins (mm, as seen) off them
//! uncrop                               take their crop away
//! labels STYLE FIRST [PREFIX]          number them: STYLE is 1, i, I, a, A or none
//! headfoot PART | PART ...             put a header and footer on them; each PART is a place and
//!                                      its text (`hl hc hr` header left, centre, right; `fl fc
//!                                      fr` footer; `<<1>>` page number, `<<n>>` page count),
//!                                      `size PT`, `margin MM` or `skipfirst`
//! headfoot off                         take those away
//! color RRGGBB                         set the selection's text colour
//! copyformat                           pick up the look of the text selected or at the cursor
//! paintroller                          press the paint roller button
//! pasteformat                          give the selection the look picked up
//! link URL | link page N               put a link over the selection
//! unlink                               take the links over the selection away
//! follow PAGE X Y [ctrl]               press on a link there, as a click (with Ctrl) does
//! shape rect|ellipse|line PAGE X1 Y1 X2 Y2
//!                                      draw a shape from corner to corner (end to end)
//! shapeline RRGGBB WIDTH               the selected shapes' line; a width of 0 is no line
//! shapefill RRGGBB|none                the selected shapes' fill
//! save                                 save over the opened file
//! quit                                 close the program
//! ```

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};
use pdfcraft_engine::LabelStyle;

use super::{PageView, PictureWrap, ShapeChange, ShapeTool, Zoom};
use crate::editing::FormatChange;
use crate::pagesetup;
use crate::trace;

/// A step done by the Organize Pages view, which is outside the page view.
#[derive(Debug)]
pub enum OrganizeStep {
    Select(Vec<usize>),
    Reverse,
    Swap,
    Interleave(PathBuf, bool),
    Replace(PathBuf),
    Split(usize, PathBuf),
    PageSize(f64, f64, bool),
    Crop(Option<[f64; 4]>),
    Labels(LabelStyle, u32, String),
    HeadFoot(String),
}

/// One thing done to the view, and how long to wait after it.
enum Step {
    Wait,
    Goto(usize),
    Zoom(f64),
    Click(usize, f64, f64, bool),
    Move(usize, f64, f64),
    Release(usize),
    Type(String),
    Key(gdk::Key, gdk::ModifierType),
    Picture(String),
    Paste(String),
    DragPicture(f64, f64, usize, u64),
    Wrap(PictureWrap),
    Bold,
    Color([f64; 3]),
    CopyFormat,
    PaintRoller,
    PasteFormat,
    Link(String),
    Unlink,
    Follow(usize, f64, f64, bool),
    Size(f64),
    Shape(ShapeTool, usize, [f64; 4]),
    ShapeStyle(Vec<ShapeChange>),
    SelectAll,
    Undo,
    Where,
    OpenOrganize,
    Organize(OrganizeStep),
    Save,
    Quit,
}

/// The colour of a hex code, each part from 0 to 1.
fn colour(code: &str) -> Option<[f64; 3]> {
    let rgb = u32::from_str_radix(code, 16).ok()?;
    let part = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.0;
    Some([part(16), part(8), part(0)])
}

fn parse(script: &str) -> VecDeque<(Step, u64)> {
    let mut steps = VecDeque::new();
    for line in script.lines() {
        let line = line.trim();
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        let numbers: Vec<f64> = rest
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        let page = |i: usize| {
            numbers
                .get(i)
                .map_or(0, |n| (*n as usize).saturating_sub(1))
        };
        let n = |i: usize| numbers.get(i).copied().unwrap_or(0.0);
        match word {
            "wait" => steps.push_back((Step::Wait, n(0) as u64)),
            "goto" => steps.push_back((Step::Goto(page(0)), 0)),
            "zoom" => steps.push_back((Step::Zoom(n(0)), 0)),
            "click" => steps.push_back((Step::Click(page(0), n(1), n(2), false), 0)),
            "dclick" => {
                steps.push_back((Step::Click(page(0), n(1), n(2), false), 0));
                steps.push_back((Step::Release(page(0)), 60));
                steps.push_back((Step::Click(page(0), n(1), n(2), true), 0));
                steps.push_back((Step::Release(page(0)), 0));
            }
            "drag" => {
                let count = (n(5) as usize).max(1);
                steps.push_back((Step::Click(page(0), n(1), n(2), false), n(6) as u64));
                for i in 1..=count {
                    let t = i as f64 / count as f64;
                    let (x, y) = (n(1) + (n(3) - n(1)) * t, n(2) + (n(4) - n(2)) * t);
                    steps.push_back((Step::Move(page(0), x, y), n(6) as u64));
                }
                steps.push_back((Step::Release(page(0)), 0));
            }
            "type" => {
                let (ms, text) = rest.split_once(' ').unwrap_or((rest, ""));
                let ms = ms.parse().unwrap_or(0);
                for ch in text.chars() {
                    steps.push_back((Step::Type(ch.to_string()), ms));
                }
            }
            "key" => {
                let name = rest.split_whitespace().next().unwrap_or("");
                let mut name = name;
                let mut held = gdk::ModifierType::empty();
                loop {
                    if let Some(rest) = name.strip_prefix("shift+") {
                        held |= gdk::ModifierType::SHIFT_MASK;
                        name = rest;
                    } else if let Some(rest) = name.strip_prefix("ctrl+") {
                        held |= gdk::ModifierType::CONTROL_MASK;
                        name = rest;
                    } else {
                        break;
                    }
                }
                if let Some(key) = gdk::Key::from_name(name) {
                    let times = rest
                        .split_whitespace()
                        .nth(1)
                        .and_then(|t| t.parse().ok())
                        .unwrap_or(1);
                    let ms = rest
                        .split_whitespace()
                        .nth(2)
                        .and_then(|t| t.parse().ok())
                        .unwrap_or(0);
                    for _ in 0..times {
                        steps.push_back((Step::Key(key, held), ms));
                    }
                }
            }
            "picture" => steps.push_back((Step::Picture(rest.to_owned()), 0)),
            "paste" => steps.push_back((Step::Paste(rest.to_owned()), 0)),
            "dragpic" => {
                let wait = (n(2) as u64).max(1) * n(3) as u64 + 100;
                steps.push_back((
                    Step::DragPicture(n(0), n(1), n(2) as usize, n(3) as u64),
                    wait,
                ));
            }
            "wrap" => {
                if let Some(mode) = PictureWrap::from_name(rest) {
                    steps.push_back((Step::Wrap(mode), 0));
                }
            }
            "bold" => steps.push_back((Step::Bold, 0)),
            "color" => {
                if let Some(rgb) = colour(rest) {
                    steps.push_back((Step::Color(rgb), 0));
                }
            }
            "shape" => {
                let mut words = rest.split_whitespace();
                let tool = words.next().and_then(ShapeTool::from_name);
                let at: Vec<f64> = words.filter_map(|w| w.parse().ok()).collect();
                if let (Some(tool), &[page, x1, y1, x2, y2]) = (tool, at.as_slice()) {
                    let page = (page as usize).saturating_sub(1);
                    steps.push_back((Step::Shape(tool, page, [x1, y1, x2, y2]), 0));
                }
            }
            "shapeline" => {
                let mut words = rest.split_whitespace();
                let line = words.next().and_then(colour);
                let width = words.next().and_then(|w| w.parse().ok());
                if let (Some(line), Some(width)) = (line, width) {
                    let changes = vec![ShapeChange::Line(line), ShapeChange::Width(width)];
                    steps.push_back((Step::ShapeStyle(changes), 0));
                }
            }
            "shapefill" => {
                if rest == "none" || colour(rest).is_some() {
                    let changes = vec![ShapeChange::Fill(colour(rest))];
                    steps.push_back((Step::ShapeStyle(changes), 0));
                }
            }
            "copyformat" => steps.push_back((Step::CopyFormat, 0)),
            "paintroller" => steps.push_back((Step::PaintRoller, 0)),
            "pasteformat" => steps.push_back((Step::PasteFormat, 0)),
            "link" => steps.push_back((Step::Link(rest.to_owned()), 0)),
            "unlink" => steps.push_back((Step::Unlink, 0)),
            "follow" => {
                let ctrl = rest.ends_with("ctrl");
                steps.push_back((Step::Follow(page(0), n(1), n(2), ctrl), 0));
            }
            "size" => steps.push_back((Step::Size(n(0)), 0)),
            "selectall" => steps.push_back((Step::SelectAll, 0)),
            "undo" => steps.push_back((Step::Undo, 0)),
            "where" => steps.push_back((Step::Where, 0)),
            "organize" => steps.push_back((Step::OpenOrganize, 0)),
            "select" => {
                let pages = (0..numbers.len()).map(page).collect();
                steps.push_back((Step::Organize(OrganizeStep::Select(pages)), 0));
            }
            "reverse" => steps.push_back((Step::Organize(OrganizeStep::Reverse), 0)),
            "swap" => steps.push_back((Step::Organize(OrganizeStep::Swap), 0)),
            "interleave" => {
                let (path, reverse) = match rest.strip_suffix(" reverse") {
                    Some(path) => (path, true),
                    None => (rest, false),
                };
                let step = OrganizeStep::Interleave(path.into(), reverse);
                steps.push_back((Step::Organize(step), 0));
            }
            "replace" => steps.push_back((Step::Organize(OrganizeStep::Replace(rest.into())), 0)),
            "split" => {
                let (count, folder) = rest.split_once(' ').unwrap_or((rest, ""));
                if let Ok(count) = count.parse() {
                    let step = OrganizeStep::Split(count, folder.into());
                    steps.push_back((Step::Organize(step), 0));
                }
            }
            "pagesize" => {
                let scale = !rest.ends_with("noscale");
                let step = OrganizeStep::PageSize(n(0), n(1), scale);
                steps.push_back((Step::Organize(step), 0));
            }
            "crop" => {
                let step = OrganizeStep::Crop(Some([n(0), n(1), n(2), n(3)]));
                steps.push_back((Step::Organize(step), 0));
            }
            "uncrop" => steps.push_back((Step::Organize(OrganizeStep::Crop(None)), 0)),
            "headfoot" => {
                let step = OrganizeStep::HeadFoot(rest.to_owned());
                steps.push_back((Step::Organize(step), 0));
            }
            "labels" => {
                let mut words = rest.splitn(3, ' ');
                let style = words.next().and_then(pagesetup::style_named);
                let first = words.next().and_then(|w| w.parse().ok());
                if let (Some(style), Some(first)) = (style, first) {
                    let prefix = words.next().unwrap_or("").to_owned();
                    let step = OrganizeStep::Labels(style, first, prefix);
                    steps.push_back((Step::Organize(step), 0));
                }
            }
            "save" => steps.push_back((Step::Save, 0)),
            "quit" => steps.push_back((Step::Quit, 0)),
            _ => {}
        }
    }
    steps
}

impl PageView {
    /// Runs the script the environment names, if any, on the document just shown.
    pub(super) fn drive_from_environment(self: &Rc<Self>) {
        let Some(path) = std::env::var_os("REDSNOUT_DRIVE") else {
            return;
        };
        // Only the first document shown is driven.
        // SAFETY: nothing else reads or writes the environment at this moment; the window's
        // own thread is the only one that looks at this variable.
        unsafe { std::env::remove_var("REDSNOUT_DRIVE") };
        let Ok(script) = std::fs::read_to_string(&path) else {
            eprintln!(
                "redsnout-editor: the script {} could not be read",
                path.display()
            );
            return;
        };
        trace::watch(&self.scroller);
        self.drive_next(parse(&script));
    }

    fn drive_next(self: &Rc<Self>, mut steps: VecDeque<(Step, u64)>) {
        let Some((step, wait)) = steps.pop_front() else {
            return;
        };
        self.drive_step(step);
        let me = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(wait), move || me.drive_next(steps));
    }

    /// A place on page `index` in points as the page's own pixels.
    fn drive_pixels(&self, index: usize, x: f64, y: f64) -> (f64, f64) {
        let per_point = self.per_point(index).unwrap_or(1.0);
        (x * per_point, y * per_point)
    }

    fn drive_step(self: &Rc<Self>, step: Step) {
        match step {
            Step::Wait => {}
            Step::Goto(page) => {
                trace::note(&format!("DRIVE goto page {}", page + 1));
                self.go_to_page(page);
            }
            Step::Zoom(factor) => {
                trace::note(&format!("DRIVE zoom {factor}"));
                self.set_zoom(Zoom::Manual(factor));
            }
            Step::Click(page, x, y, double) => {
                trace::note(&format!("DRIVE click page {} at {x:.0} {y:.0}", page + 1));
                let (px, py) = self.drive_pixels(page, x, y);
                let _t = trace::timed("click");
                self.click(page, px, py, if double { 2 } else { 1 }, false);
            }
            Step::Move(page, x, y) => {
                trace::note(&format!("DRIVE move to {x:.0} {y:.0}"));
                let (px, py) = self.drive_pixels(page, x, y);
                let _t = trace::timed("drag");
                self.drag(page, px, py, false);
            }
            Step::Release(page) => {
                trace::note("DRIVE release");
                let _t = trace::timed("release");
                self.finish_picture_drag(page);
                self.paint_if_selected();
            }
            Step::Type(text) => {
                trace::note(&format!("DRIVE type {text:?}"));
                let _t = trace::timed("type");
                self.type_text(&text);
            }
            Step::Key(key, held) => {
                trace::note(&format!("DRIVE key {:?} {held:?}", key.name()));
                let _t = trace::timed("key");
                let _ = self.key(key, held);
            }
            Step::Picture(path) => {
                trace::note("DRIVE add picture");
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let _t = trace::timed("add picture");
                        self.add_picture("picture.png", bytes);
                    }
                    Err(e) => eprintln!("redsnout-editor: {path}: {e}"),
                }
            }
            Step::Paste(path) => {
                trace::note("DRIVE paste");
                match std::fs::read_to_string(&path) {
                    Ok(raw) => {
                        let _t = trace::timed("paste");
                        self.paste_text(&raw, false);
                    }
                    Err(e) => eprintln!("redsnout-editor: {path}: {e}"),
                }
            }
            Step::DragPicture(dx, dy, count, ms) => {
                // The selected picture's middle, then the same steps as `drag`.
                let Some((page, rect)) = self.picture.borrow().as_ref().map(|s| (s.page, s.rect))
                else {
                    trace::note("DRIVE dragpic: no picture is selected");
                    return;
                };
                let (x, y) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
                let count = count.max(1);
                let mut steps = VecDeque::new();
                steps.push_back((Step::Click(page, x, y, false), ms));
                for i in 1..=count {
                    let t = i as f64 / count as f64;
                    steps.push_back((Step::Move(page, x + dx * t, y + dy * t), ms));
                }
                steps.push_back((Step::Release(page), 0));
                self.drive_next(steps);
            }
            Step::Wrap(mode) => {
                trace::note(&format!("DRIVE wrap {}", mode.name()));
                let _t = trace::timed("wrap");
                self.set_picture_wrap(mode);
            }
            Step::Bold => {
                trace::note("DRIVE bold");
                let _t = trace::timed("bold");
                self.format(FormatChange::Bold);
            }
            Step::Color(rgb) => {
                trace::note(&format!("DRIVE color {rgb:?}"));
                self.format(FormatChange::Color(rgb));
            }
            Step::CopyFormat => {
                trace::note("DRIVE copy formatting");
                let _ = self.copy_formatting();
            }
            Step::PaintRoller => {
                trace::note("DRIVE paint roller");
                self.toggle_painting();
            }
            Step::PasteFormat => {
                trace::note("DRIVE paste formatting");
                self.paste_formatting();
            }
            Step::Link(target) => {
                trace::note(&format!("DRIVE link {target}"));
                match crate::links::parse_target(&target, self.page_count()) {
                    Ok(action) => self.set_link(Some(action)),
                    Err(e) => eprintln!("DRIVE link: {e}"),
                }
            }
            Step::Unlink => {
                trace::note("DRIVE unlink");
                self.set_link(None);
            }
            Step::Follow(page, x, y, ctrl) => {
                let (px, py) = self.drive_pixels(page, x, y);
                let found = self.press_link(page, px, py, ctrl);
                trace::note(&format!("DRIVE follow: link to follow {found}"));
                self.follow_pressed_link();
                eprintln!(
                    "DRIVE follow {found}, now on page {}",
                    self.current_page() + 1
                );
            }
            Step::Shape(tool, page, [x1, y1, x2, y2]) => {
                trace::note(&format!("DRIVE shape {tool:?} page {}", page + 1));
                let _t = trace::timed("shape");
                self.add_shape(page, tool, (x1, y1), (x2, y2));
            }
            Step::ShapeStyle(changes) => {
                trace::note(&format!("DRIVE shape style {changes:?}"));
                let _t = trace::timed("shape style");
                self.set_shape_style(&changes);
            }
            Step::Size(points) => {
                trace::note(&format!("DRIVE size {points}"));
                let _t = trace::timed("size");
                self.format(FormatChange::FontSize(points));
            }
            Step::SelectAll => {
                trace::note("DRIVE select all");
                let _t = trace::timed("select all");
                self.select_all();
            }
            Step::Undo => {
                trace::note("DRIVE undo");
                let _t = trace::timed("undo");
                self.undo();
            }
            Step::Where => {
                let edit = self.edit.borrow();
                let here = edit.as_ref().map(|e| {
                    let at = e.draft.cursor.min(e.draft.text.len());
                    let (a, b) = e.draft.text.split_at(e.draft.text.floor_char_boundary(at));
                    format!("page {} block {} text {a:?}|{b:?}", e.page + 1, e.block)
                });
                eprintln!("DRIVE where {:?} {here:?}", self.caret_place());
            }
            Step::OpenOrganize => {
                trace::note("DRIVE organize");
                let _ = self.scroller.activate_action("win.organize", None);
            }
            Step::Organize(step) => {
                trace::note(&format!("DRIVE {step:?}"));
                let _t = trace::timed("organize");
                if let Some(run) = self.on_drive_organize.borrow().as_ref() {
                    run(&step);
                }
            }
            Step::Save => {
                trace::note("DRIVE save");
                let _t = trace::timed("save");
                self.save();
            }
            Step::Quit => {
                trace::note("DRIVE quit");
                if let Some(window) = self.scroller.root().and_downcast::<gtk::Window>() {
                    window.close();
                }
            }
        }
    }
}
