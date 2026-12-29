//! Reads formatted text from the clipboard (HTML), as browsers and word processors put it there.
//!
//! The reading is done by craft-html, the reader WordCraft uses. What it finds comes in with its
//! structure (headings, lists, tables, links, bold and the like) but in this document's own font,
//! sizes and colours: a page's own do not fit on paper, and the light text of a dark page could not
//! be read there.

use std::sync::Arc;

use wordcraft_doc::numbering::Numbering;
use wordcraft_doc::props::CharProps;
use wordcraft_doc::styles::StyleSheet;
use wordcraft_doc::{Block, Blocks, Document, ParaProps, Paragraph, Table};

use super::formula;
use super::latex::{self, Piece};

/// The font the reader gives text marked as program code.
const CODE_FONT: &str = "Courier New";
/// Tables within tables are read this deep.
const DEPTH_MAX: usize = 8;

/// The text in `html` as a document whose tables are `width` points wide; `None` when there is
/// nothing in it to paste.
pub fn read(html: &[u8], width: f32) -> Option<Document> {
    let html = katex_once(&craft_html::doc::decode(html));
    let read = craft_html::doc::import(&html);
    let read_width = read.last_section.text_width();
    // The reader has a document type of its own, which is written the same way as WordCraft's.
    let json = serde_json::to_vec(&(&read.body, &read.styles, &read.numbering)).ok()?;
    let (body, styles, numbering): (Blocks, Arc<StyleSheet>, Arc<Numbering>) =
        serde_json::from_slice(&json).ok()?;
    let mut doc = Document::new();
    doc.body = body;
    doc.styles = styles;
    doc.numbering = numbering;
    doc.media = read.media;
    for block in &mut doc.body {
        clean(Arc::make_mut(block), width / read_width, 0);
    }
    let something = doc.body.iter().any(|b| match &**b {
        Block::Para(p) => !p.text.trim().is_empty(),
        Block::Table(_) => true,
    });
    something.then_some(doc)
}

/// Leaves each formula of a page that shows them with KaTeX (ChatGPT and many others) in once. A
/// browser copies it twice, as MathML and as the loose letters seen on the page. Its LaTeX takes
/// the place of both where the browser copies that too (Chrome does not); else the letters go.
fn katex_once(html: &str) -> String {
    const FORMULA: &str = "class=\"katex\"";
    const LETTERS: &str = "class=\"katex-html\"";
    const LATEX: &str = "<annotation encoding=\"application/x-tex\">";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(found) = rest.find(FORMULA) {
        let start = rest[..found].rfind('<').unwrap_or(found);
        let end = start + span_len(&rest[start..]);
        let latex = rest[start..end]
            .split_once(LATEX)
            .and_then(|(_, after)| after.split_once("</annotation>"))
            .map(|(latex, _)| latex.trim());
        out.push_str(&rest[..start]);
        let Some(latex) = latex else {
            let whole = &rest[start..end];
            let letters = whole.find(LETTERS).and_then(|at| whole[..at].rfind('<'));
            if let Some(from) = letters.filter(|_| whole.contains("<math")) {
                out.push_str(&whole[..from]);
                out.push_str(&whole[from + span_len(&whole[from..])..]);
            } else {
                out.push_str(whole);
            }
            rest = &rest[end..];
            continue;
        };
        let around = out.rfind('<').map_or("", |tag| &out[tag..]);
        let display = around.contains("katex-display");
        let (open, close) = if display {
            ("\\[", "\\]")
        } else {
            ("\\(", "\\)")
        };
        out.extend([open, latex, close]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The length of the `span` that `html` starts with, the ones inside it and its end included.
fn span_len(html: &str) -> usize {
    let mut open = 0_i32;
    for (at, _) in html.match_indices('<') {
        let tag = &html[at..];
        if tag.starts_with("<span") {
            open += 1;
        } else if tag.starts_with("</span") {
            open -= 1;
            if open <= 0 {
                return at + tag.find('>').map_or(tag.len(), |end| end + 1);
            }
        }
    }
    html.len()
}

/// Takes out of a block what belongs to the page it comes from.
fn clean(block: &mut Block, scale: f32, depth: usize) {
    match block {
        Block::Para(p) => clean_paragraph(p),
        Block::Table(t) => clean_table(t, scale, depth),
    }
}

fn clean_paragraph(p: &mut Paragraph) {
    let old = std::mem::take(&mut p.props);
    p.props = ParaProps {
        // A line across the page is an empty paragraph with a border.
        borders: old.borders.filter(|_| p.text.trim().is_empty()),
        style: old.style,
        numbering: old.numbering,
        list_item: old.list_item,
        align: old.align,
        bidi: old.bidi,
        ..ParaProps::default()
    };
    for run in &mut p.runs {
        run.props = clean_look(&run.props);
    }
    p.mark = CharProps::default();
    p.touch();
    make_formulas(p);
}

fn clean_look(old: &CharProps) -> CharProps {
    let on = |v: Option<bool>| v.filter(|on| *on);
    CharProps {
        bold: on(old.bold),
        italic: on(old.italic),
        strike: on(old.strike),
        // The link's style brings its own line.
        underline: old.underline.filter(|_| old.link.is_none()),
        vert_align: old.vert_align,
        font: old.font.clone().filter(|f| f == CODE_FONT),
        style: old.link.as_ref().map(|_| "Hyperlink".to_owned()),
        link: old.link.clone(),
        ..CharProps::default()
    }
}

fn clean_table(t: &mut Table, scale: f32, depth: usize) {
    t.props.style = Some("TableGrid".to_owned());
    t.props.borders = None;
    t.props.shading = None;
    for column in &mut t.grid {
        *column *= scale;
    }
    for cell in t.rows.iter_mut().flat_map(|row| &mut row.cells) {
        cell.props.width = cell.props.width.map(|w| w * scale);
        cell.props.shading = None;
        cell.props.borders = None;
        cell.props.margins = None;
        if depth < DEPTH_MAX {
            for block in &mut cell.blocks {
                clean(Arc::make_mut(block), scale, depth + 1);
            }
        }
    }
}

/// Turns the LaTeX between dollar signs in a paragraph into formulas.
fn make_formulas(p: &mut Paragraph) {
    let pieces = latex::split(&p.text);
    let alone = pieces.len() == 1;
    // From the end, so that the places before stay right.
    let mut end = p.len();
    for piece in pieces.into_iter().rev() {
        let (Piece::Text(written) | Piece::Formula { written, .. }) = &piece;
        let start = end - written.len();
        if let Piece::Formula {
            source, display, ..
        } = &piece
            && let Some(formula) = formula(source, *display && alone)
        {
            let look = p.props_of_char(start).clone();
            if p.delete(start, end).is_ok() {
                // The text just taken out left a valid place.
                let _ = p.insert_object(start, formula, &look);
            }
        }
        end = start;
    }
}
