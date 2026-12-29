//! The editor for documents made in Redsnout Editor (trial): a WordCraft document, the selection in it
//! and its undo steps. No GTK here; the page area that shows it is in `view.rs`.
//!
//! WordCraft changes the text, breaks lines and pages, and says where a click lands and where the
//! caret stands. This file decides what a key means, and keeps the selection and the undo steps.

mod html;
pub mod latex;
pub mod view;

use std::sync::Arc;

use wordcraft_doc::edit::Fragment;
use wordcraft_doc::math::{Math, parse_linear};
use wordcraft_doc::math_latex::{parse_latex, to_latex};
use wordcraft_doc::para::{InlineObject, OBJ};
use wordcraft_doc::props::{CharProps, ParaProps};
use wordcraft_doc::{Block, Cell, Document, Paragraph, Pos, Row, StoryRef, Table};
use wordcraft_layout::{
    DocLayout, LayoutCache, LayoutOptions, autofit_widths, layout, measure_table_columns,
};

use latex::Piece;

/// The font and size of new text.
const FONT: &str = "Adwaita Sans";
const FONT_SIZE: f32 = 11.0;
/// A4 with 2.54 cm margins, in points.
const PAGE: (f32, f32) = (595.28, 841.89);
const MARGIN: f32 = 72.0;
/// Undo steps kept.
const UNDO_MAX: usize = 100;

type Result<T> = std::result::Result<T, String>;

/// From where the selection started (`anchor`) to the caret (`focus`).
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub anchor: Pos,
    pub focus: Pos,
}

impl Selection {
    fn caret(pos: Pos) -> Self {
        Self {
            anchor: pos.clone(),
            focus: pos,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    /// Start and end in document order.
    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.focus {
            (self.anchor.clone(), self.focus.clone())
        } else {
            (self.focus.clone(), self.anchor.clone())
        }
    }
}

/// Where an arrow key or its relatives take the caret.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

/// The document as it was before a change. Copying one is cheap: paragraphs are shared.
struct Step {
    doc: Document,
    sel: Selection,
}

pub struct Editor {
    doc: Document,
    sel: Selection,
    /// The look chosen for the next typed letter (Ctrl+B with nothing selected).
    pending: Option<CharProps>,
    /// The place across the page that Up and Down keep to.
    goal_x: Option<f32>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Typing goes on in the newest undo step.
    typing: bool,
    cache: LayoutCache,
    pages: Arc<DocLayout>,
    /// What was last copied here, with its look, and the plain text that went to the clipboard.
    copied: Option<(String, Fragment)>,
}

impl Editor {
    /// A blank A4 page.
    pub fn new() -> Self {
        let mut doc = Document::new();
        let styles = Arc::make_mut(&mut doc.styles);
        styles.default_chr.font = Some(FONT.into());
        styles.default_chr.size = Some(FONT_SIZE);
        let page = &mut doc.last_section;
        (page.page_w, page.page_h) = PAGE;
        page.margin_top = MARGIN;
        page.margin_bottom = MARGIN;
        page.margin_left = MARGIN;
        page.margin_right = MARGIN;
        let sel = Selection::caret(doc.start_of(StoryRef::Body));
        let mut editor = Self {
            doc,
            sel,
            pending: None,
            goal_x: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            cache: LayoutCache::new(),
            pages: Arc::default(),
            copied: None,
        };
        editor.lay_out();
        editor
    }

    pub fn doc(&self) -> &Document {
        &self.doc
    }

    /// The pages as laid out after the last change.
    pub fn pages(&self) -> &Arc<DocLayout> {
        &self.pages
    }

    pub fn selection(&self) -> &Selection {
        &self.sel
    }

    fn lay_out(&mut self) {
        let options = LayoutOptions::default();
        self.pages = Arc::new(layout(&self.doc, &mut self.cache, &options));
    }

    // Changes.

    /// Makes one change: keeps the document as it was as an undo step (unless `joins` the one
    /// before), and puts it back if the change fails.
    fn change(&mut self, joins: bool, f: impl FnOnce(&mut Self) -> Result<Pos>) -> Result<()> {
        let before = Step {
            doc: self.doc.clone(),
            sel: self.sel.clone(),
        };
        match f(self) {
            Ok(caret) => {
                self.sel = Selection::caret(caret);
                if !joins || self.undo.is_empty() {
                    self.undo.push(before);
                    if self.undo.len() > UNDO_MAX {
                        self.undo.remove(0);
                    }
                }
                self.redo.clear();
                self.goal_x = None;
                self.typing = false;
                self.lay_out();
                Ok(())
            }
            Err(e) => {
                self.doc = before.doc;
                self.sel = before.sel;
                Err(e)
            }
        }
    }

    /// Takes the selected text out; gives where the caret then stands.
    fn take_out_selection(&mut self) -> Result<Pos> {
        let (a, b) = self.sel.ordered();
        self.doc.delete_range(&a, &b).map_err(|e| e.to_string())
    }

    /// The look typed text gets.
    fn typing_look(&self) -> CharProps {
        self.pending.clone().unwrap_or_else(|| {
            let (a, b) = self.sel.ordered();
            self.doc.para_at(&a).map_or_else(CharProps::default, |p| {
                if a == b {
                    let look = p.props_at(a.off);
                    // What is typed behind a link is not part of it.
                    let goes_on = a.off < p.len() && p.props_of_char(a.off).link == look.link;
                    if goes_on {
                        look.clone()
                    } else {
                        look.unlinked()
                    }
                } else {
                    p.props_of_char(a.off).clone()
                }
            })
        })
    }

    /// Types `text` (no paragraph breaks) at the caret, in place of the selection. A `$…$` or
    /// `\(…\)` that `text` completes becomes a formula, as an undo step of its own.
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let look = self.typing_look();
        // A word and the space after it are one undo step.
        let starts_word = text.starts_with(|c: char| !c.is_whitespace())
            && self.char_before_caret().is_some_and(|c| c.is_whitespace());
        let joins = self.typing && self.sel.is_empty() && !starts_word;
        self.change(joins, |me| {
            let at = me.take_out_selection()?;
            me.doc
                .insert_text(&at, text, &look)
                .map_err(|e| e.to_string())
        })?;
        self.pending = None;
        self.typing = true;
        if text.ends_with(['$', ')', ']']) {
            self.finish_formula(&look)?;
        }
        Ok(())
    }

    /// Puts in what an input method gives: a letter, or a whole text picked in a clipboard
    /// history, whose lines become paragraphs as in a paste.
    pub fn commit_text(&mut self, text: &str) -> Result<()> {
        if text.contains(['\n', '\r']) {
            self.paste(text)
        } else {
            self.type_text(text)
        }
    }

    fn char_before_caret(&self) -> Option<char> {
        let pos = &self.sel.focus;
        self.doc
            .para_at(pos)?
            .text
            .get(..pos.off)?
            .chars()
            .next_back()
    }

    /// Turns the LaTeX that ends at the caret, if there is any, into a formula.
    fn finish_formula(&mut self, look: &CharProps) -> Result<()> {
        let end = self.sel.focus.clone();
        let found = self
            .doc
            .para_at(&end)
            .and_then(|p| p.text.get(..end.off))
            .and_then(latex::ending_formula);
        let Some((from, source, display)) = found else {
            return Ok(());
        };
        // On a line with other text the formula is a small one.
        let alone = self
            .doc
            .para_at(&end)
            .is_some_and(|p| from == 0 && p.len() == end.off);
        let Some(formula) = formula(&source, display && alone) else {
            return Ok(());
        };
        let start = Pos {
            off: from,
            ..end.clone()
        };
        self.change(false, |me| {
            let at = me
                .doc
                .delete_range(&start, &end)
                .map_err(|e| e.to_string())?;
            me.doc
                .insert_object(&at, formula, look)
                .map_err(|e| e.to_string())
        })
    }

    /// Enter. In an empty list item it ends the list; behind a heading plain text follows.
    pub fn new_paragraph(&mut self) -> Result<()> {
        self.change(false, |me| {
            let at = me.take_out_selection()?;
            let (ends_list, plain_next) = me.doc.para_at(&at).map_or((false, false), |p| {
                let heading = p.props.style.as_ref();
                let heading = heading.is_some_and(|s| s.starts_with("Heading"));
                let in_list = p.props.numbering.is_some();
                (p.is_empty() && in_list, heading && at.off == p.len())
            });
            let new = if ends_list {
                at
            } else {
                me.doc.split_paragraph(&at).map_err(|e| e.to_string())?
            };
            if ends_list || plain_next {
                let p = me
                    .doc
                    .para_mut(new.story, &new.path)
                    .map_err(|e| e.to_string())?;
                p.props = ParaProps::default();
                p.mark = CharProps::default();
                p.touch();
            }
            Ok(new)
        })
    }

    /// Backspace, and with `word` Ctrl+Backspace. Behind a formula it brings back the LaTeX
    /// the formula was made from without its last sign, so that it can be corrected; typing that
    /// sign again makes the formula.
    pub fn backspace(&mut self, word: bool) -> Result<()> {
        if !self.sel.is_empty() {
            return self.delete_selection();
        }
        if let Some((from, source)) = self.formula_before_caret() {
            let look = self.typing_look();
            return self.change(false, |me| {
                let end = me.sel.focus.clone();
                let at = me
                    .doc
                    .delete_range(&from, &end)
                    .map_err(|e| e.to_string())?;
                let open = source.strip_suffix('$').unwrap_or(&source);
                me.doc
                    .insert_text(&at, open, &look)
                    .map_err(|e| e.to_string())
            });
        }
        let end = self.sel.focus.clone();
        let start = match self.doc.para_at(&end) {
            Some(p) if end.off > 0 && !word => Pos {
                off: p.backspace_from(end.off),
                ..end.clone()
            },
            _ => self.step(&end, if word { Move::WordLeft } else { Move::Left }),
        };
        self.delete_between(&start, &end)
    }

    /// Delete, and with `word` Ctrl+Delete.
    pub fn delete_forward(&mut self, word: bool) -> Result<()> {
        if !self.sel.is_empty() {
            return self.delete_selection();
        }
        let start = self.sel.focus.clone();
        let end = self.step(&start, if word { Move::WordRight } else { Move::Right });
        self.delete_between(&start, &end)
    }

    pub fn delete_selection(&mut self) -> Result<()> {
        let (a, b) = self.sel.ordered();
        self.delete_between(&a, &b)
    }

    fn delete_between(&mut self, a: &Pos, b: &Pos) -> Result<()> {
        if a == b {
            return Ok(());
        }
        self.change(false, |me| {
            me.doc.delete_range(a, b).map_err(|e| e.to_string())
        })
    }

    /// The formula right before the caret: where it starts and its LaTeX between dollar signs.
    fn formula_before_caret(&self) -> Option<(Pos, String)> {
        let pos = &self.sel.focus;
        let off = pos.off.checked_sub(OBJ.len_utf8())?;
        let para = self.doc.para_at(pos)?;
        let source = formula_source(para.object_at(off)?)?;
        Some((Pos { off, ..pos.clone() }, source))
    }

    /// Bold or italic on the selection, or for the letters typed next.
    fn toggle(
        &mut self,
        on: impl Fn(&CharProps) -> bool,
        set: impl Fn(&mut CharProps, bool),
    ) -> Result<()> {
        if self.sel.is_empty() {
            let mut look = self.typing_look();
            let now = on(&look);
            set(&mut look, !now);
            self.pending = Some(look);
            self.typing = false;
            return Ok(());
        }
        let (a, b) = self.sel.ordered();
        let all_on = self.doc.paths_between(&a, &b).iter().all(|path| {
            let Some(p) = self.doc.para(a.story, path) else {
                return true;
            };
            let from = if *path == a.path { a.off } else { 0 };
            let to = if *path == b.path { b.off } else { p.len() };
            p.run_ranges()
                .filter(|(r, _)| r.start < to && r.end > from)
                .all(|(_, look)| on(look))
        });
        let kept = self.sel.clone();
        self.change(false, |me| {
            me.doc
                .format_range(&a, &b, &|look| set(look, !all_on))
                .map_err(|e| e.to_string())?;
            Ok(b.clone())
        })?;
        self.sel = kept;
        Ok(())
    }

    pub fn toggle_bold(&mut self) -> Result<()> {
        self.toggle(|l| l.bold == Some(true), |l, on| l.bold = Some(on))
    }

    pub fn toggle_italic(&mut self) -> Result<()> {
        self.toggle(|l| l.italic == Some(true), |l, on| l.italic = Some(on))
    }

    // Undo.

    pub fn undo(&mut self) {
        if let Some(step) = self.undo.pop() {
            let now = self.swap_in(step);
            self.redo.push(now);
        }
    }

    pub fn redo(&mut self) {
        if let Some(step) = self.redo.pop() {
            let now = self.swap_in(step);
            self.undo.push(now);
        }
    }

    fn swap_in(&mut self, step: Step) -> Step {
        let now = Step {
            doc: std::mem::replace(&mut self.doc, step.doc),
            sel: std::mem::replace(&mut self.sel, step.sel),
        };
        self.pending = None;
        self.goal_x = None;
        self.typing = false;
        self.lay_out();
        now
    }

    // The clipboard.

    /// The selected text for the clipboard, formulas as LaTeX; `None` with nothing selected.
    pub fn copy(&mut self) -> Option<String> {
        if self.sel.is_empty() {
            return None;
        }
        let (a, b) = self.sel.ordered();
        let fragment = self.doc.copy_range(&a, &b);
        let text = plain_text(&fragment);
        self.copied = Some((text.clone(), fragment));
        Some(text)
    }

    /// Puts `text` from the clipboard in place of the selection. What was copied here comes with
    /// its look; other text takes the look of the place, and LaTeX in it becomes formulas.
    pub fn paste(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let fragment = match &self.copied {
            Some((copied, fragment)) if copied == text => fragment.clone(),
            _ => fragment_of(text, &self.typing_look()),
        };
        self.change(false, |me| {
            let at = me.take_out_selection()?;
            me.doc
                .insert_fragment(&at, &fragment)
                .map_err(|e| e.to_string())
        })?;
        self.pending = None;
        Ok(())
    }

    /// Puts formatted text from another program (HTML) in place of the selection. Gives `false`,
    /// with nothing changed, when there is no text in it.
    pub fn paste_html(&mut self, html: &[u8]) -> Result<bool> {
        let Some(pasted) = html::read(html, self.doc.last_section.text_width()) else {
            return Ok(false);
        };
        self.change(false, |me| {
            let at = me.take_out_selection()?;
            let was_empty = me.doc.para_at(&at).is_some_and(Paragraph::is_empty);
            let mut fragment = me.doc.adopt(pasted);
            for block in &mut fragment.blocks {
                if let Block::Table(table) = block {
                    fit_columns(&me.doc, table);
                }
            }
            let end = me
                .doc
                .insert_fragment(&at, &fragment)
                .map_err(|e| e.to_string())?;
            // One paragraph goes into the one at the caret; an empty one becomes like it.
            if was_empty && let [Block::Para(only)] = fragment.blocks.as_slice() {
                let p = me
                    .doc
                    .para_mut(at.story, &at.path)
                    .map_err(|e| e.to_string())?;
                p.props = only.props.clone();
                p.touch();
            }
            Ok(end)
        })?;
        self.pending = None;
        Ok(true)
    }

    // The caret and the selection.

    fn select(&mut self, sel: Selection) {
        self.sel = sel;
        self.pending = None;
        self.typing = false;
    }

    /// Moves the caret; with `extend` (Shift) the selection grows to it.
    pub fn move_caret(&mut self, to: Move, extend: bool) {
        // Left and Right first go to the selection's end on that side.
        if !extend && !self.sel.is_empty() && matches!(to, Move::Left | Move::Right) {
            let (a, b) = self.sel.ordered();
            self.goal_x = None;
            self.select(Selection::caret(if to == Move::Left { a } else { b }));
            return;
        }
        let from = self.sel.focus.clone();
        let pos = if matches!(to, Move::Up | Move::Down) {
            let dir = if to == Move::Up { -1 } else { 1 };
            match self.pages.vertical(&from, self.goal_x, dir, 0) {
                Some((pos, x)) => {
                    self.goal_x = Some(x);
                    pos
                }
                // The first line's start, the last line's end.
                None if to == Move::Up => self.step(&from, Move::LineStart),
                None => self.step(&from, Move::LineEnd),
            }
        } else {
            self.goal_x = None;
            self.step(&from, to)
        };
        self.go_to(pos, extend);
    }

    /// Puts the caret at `pos`; with `extend` the selection grows to it.
    pub fn go_to(&mut self, pos: Pos, extend: bool) {
        let anchor = if extend {
            self.sel.anchor.clone()
        } else {
            pos.clone()
        };
        self.select(Selection { anchor, focus: pos });
    }

    /// The place in the text under a point of a page, in points from the page's corner.
    pub fn place_at(&self, page: usize, x: f32, y: f32) -> Option<Pos> {
        self.pages.hit(page, x, y, StoryRef::Body)
    }

    /// A click in the text: `times` 2 selects the word, 3 the paragraph.
    pub fn click(&mut self, pos: Pos, times: i32, extend: bool) {
        self.goal_x = None;
        let Some(p) = self.doc.para_at(&pos).filter(|_| times > 1 && !extend) else {
            self.go_to(pos, extend);
            return;
        };
        let (a, b) = if times == 2 {
            // The spaces after the word stay out, as in Google Docs.
            let (a, b) = p.word_at(pos.off);
            let word = p.text.get(a..b).unwrap_or_default();
            let kept = word.trim_end_matches(' ').len();
            (a, if kept == 0 { b } else { a + kept })
        } else {
            (0, p.len())
        };
        self.select(Selection {
            anchor: Pos {
                off: a,
                ..pos.clone()
            },
            focus: Pos { off: b, ..pos },
        });
    }

    pub fn select_all(&mut self) {
        self.goal_x = None;
        self.select(Selection {
            anchor: self.doc.start_of(StoryRef::Body),
            focus: self.doc.end_of(StoryRef::Body),
        });
    }

    /// One step from `pos` (any [`Move`] but Up and Down).
    fn step(&self, pos: &Pos, to: Move) -> Pos {
        let at = |off| Pos { off, ..pos.clone() };
        let Some(p) = self.doc.para_at(pos) else {
            return pos.clone();
        };
        match to {
            Move::Left | Move::WordLeft if pos.off == 0 => {
                match self.doc.prev_para(pos.story, &pos.path) {
                    Some(path) => {
                        let off = self.doc.para(pos.story, &path).map_or(0, Paragraph::len);
                        Pos::new(pos.story, path, off)
                    }
                    None => pos.clone(),
                }
            }
            Move::Right | Move::WordRight if pos.off >= p.len() => {
                match self.doc.next_para(pos.story, &pos.path) {
                    Some(path) => Pos::new(pos.story, path, 0),
                    None => pos.clone(),
                }
            }
            Move::Left => at(p.prev_boundary(pos.off)),
            Move::Right => at(p.next_boundary(pos.off)),
            Move::WordLeft => at(p.word_start(pos.off)),
            Move::WordRight => at(p.word_end(pos.off)),
            Move::LineStart => self
                .pages
                .line_bounds(pos, 0)
                .map_or_else(|| at(0), |(start, _)| start),
            Move::LineEnd => self
                .pages
                .line_bounds(pos, 0)
                .map_or_else(|| at(p.len()), |(_, end)| end),
            Move::DocStart => self.doc.start_of(pos.story),
            Move::DocEnd => self.doc.end_of(pos.story),
            Move::Up | Move::Down => pos.clone(),
        }
    }
}

/// Shares a table's width out among its columns by what is in them. A table with too many long
/// words for that keeps its columns, rather than run off the page.
fn fit_columns(doc: &Document, table: &mut Table) {
    let whole: f32 = table.grid.iter().sum();
    let widths = autofit_widths(&measure_table_columns(doc, table), whole);
    if widths.len() != table.grid.len() || widths.iter().sum::<f32>() > whole + 0.5 {
        return;
    }
    table.grid = widths;
    for r in 0..table.rows.len() {
        for c in 0..table.rows[r].cells.len() {
            let first = table.grid_col(r, c);
            let props = &mut table.rows[r].cells[c].props;
            let columns = table.grid.iter().skip(first).take(props.span as usize);
            props.width = Some(columns.sum());
        }
    }
}

/// The formula `source` (LaTeX without its dollar signs) describes; `None` when it is empty. The
/// source is kept with it as it was written: WordCraft's own way of writing LaTeX is another one
/// (`{x}^{2}` for `x^2`).
fn formula(source: &str, display: bool) -> Option<InlineObject> {
    let nodes = parse_latex(source);
    if nodes.is_empty() {
        return None;
    }
    Some(InlineObject::Equation {
        linear: source.to_owned(),
        display,
        math: Math {
            nodes,
            ..Math::default()
        },
    })
}

/// A formula as LaTeX between dollar signs; `None` for any other object.
fn formula_source(object: &InlineObject) -> Option<String> {
    let InlineObject::Equation {
        linear,
        display,
        math,
    } = object
    else {
        return None;
    };
    let mark = if *display { "$$" } else { "$" };
    // The text kept with a formula made elsewhere is not LaTeX, and may be all there is of it.
    let source = if math.nodes.is_empty() {
        to_latex(&parse_linear(linear))
    } else if parse_latex(linear) == math.nodes {
        linear.clone()
    } else {
        to_latex(&math.nodes)
    };
    Some(format!("{mark}{source}{mark}"))
}

/// The text of what was copied: a line for each paragraph and table row, the cells of a row with
/// tabs between them, formulas as LaTeX.
fn plain_text(fragment: &Fragment) -> String {
    let lines: Vec<String> = fragment.blocks.iter().map(block_text).collect();
    lines.join("\n")
}

fn block_text(block: &Block) -> String {
    match block {
        Block::Para(p) => {
            let mut out = String::new();
            for (off, c) in p.text.char_indices() {
                if c == OBJ {
                    out.extend(p.object_at(off).and_then(formula_source));
                } else {
                    out.push(c);
                }
            }
            out
        }
        Block::Table(t) => {
            let cell = |c: &Cell| {
                let blocks: Vec<String> = c.blocks.iter().map(|b| block_text(b)).collect();
                blocks.join(" ")
            };
            let row = |r: &Row| r.cells.iter().map(cell).collect::<Vec<_>>().join("\t");
            t.rows.iter().map(row).collect::<Vec<_>>().join("\n")
        }
    }
}

/// Text from another program as paragraphs in the given look, its LaTeX as formulas.
fn fragment_of(text: &str, look: &CharProps) -> Fragment {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut paragraphs = vec![Paragraph::with_text("", look.clone())];
    for piece in latex::split(&text) {
        match piece {
            Piece::Text(text) => {
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        paragraphs.push(Paragraph::with_text("", look.clone()));
                    }
                    add_text(&mut paragraphs, line, look);
                }
            }
            Piece::Formula {
                source,
                display,
                written,
            } => {
                let added = formula(&source, display).is_some_and(|f| {
                    paragraphs.last_mut().is_some_and(|p| {
                        let end = p.len();
                        p.insert_object(end, f, look).is_ok()
                    })
                });
                if !added {
                    add_text(&mut paragraphs, &written, look);
                }
            }
        }
    }
    // A formula that shares its line with text is a small one.
    for p in &mut paragraphs {
        let alone = p.text.chars().filter(|c| !c.is_whitespace()).count() == 1;
        for object in &mut p.objects {
            if let InlineObject::Equation { display, .. } = object {
                *display = *display && alone;
            }
        }
    }
    let blocks = paragraphs.into_iter().map(Block::Para).collect();
    Fragment::new(blocks, Default::default(), Default::default())
}

fn add_text(paragraphs: &mut [Paragraph], text: &str, look: &CharProps) {
    if let Some(p) = paragraphs.last_mut() {
        let end = p.len();
        // The end of a paragraph is always a place text can go.
        let _ = p.insert_text(end, text, look);
    }
}

#[cfg(test)]
mod tests;
