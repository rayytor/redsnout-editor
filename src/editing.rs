//! Typing into a paragraph: the draft text and its cursor, and where the cursor sits on the page.
//!
//! The engine draws the paragraph; its text layer gives the box of every letter on the page.
//! The draft is matched to those letters by its visible characters (spaces and hyphens left
//! out, as a rewrap adds and removes them), so the cursor can be drawn at a letter's edge and a
//! click can be turned into a place in the draft. Nothing here knows about GTK.

use std::ops::Range;

use pdfcraft_render::PageText;

/// One letter of the page's text layer, in page points (y down).
#[derive(Clone, Debug, PartialEq)]
pub struct Letter {
    pub ch: char,
    /// [x0, y0, x1, y1].
    pub rect: [f64; 4],
    /// The text layer's line number.
    pub line: u32,
}

/// The page's letters in drawing order. A glyph that stands for several characters (a
/// ligature such as "fi") is split evenly across its width.
pub fn page_letters(text: &PageText) -> Vec<Letter> {
    let mut out = Vec::new();
    for (index, glyph) in text.glyphs.iter().enumerate() {
        let line = text.line_of.get(index).copied().unwrap_or(0);
        let chars: Vec<char> = expand_ligatures(&glyph.text).chars().collect();
        let [x0, y0, x1, y1] = glyph.rect.map(f64::from);
        let step = (x1 - x0) / chars.len().max(1) as f64;
        for (i, &ch) in chars.iter().enumerate() {
            let left = x0 + step * i as f64;
            out.push(Letter {
                ch,
                rect: [left, y0, left + step, y1],
                line,
            });
        }
    }
    out
}

/// The shortest piece of a paragraph matched on its own (see [`Placement::find`]).
const MIN_PIECE: usize = 3;
/// More pieces than this and the paragraph counts as not found.
const MAX_PIECES: usize = 32;

/// Characters that count when matching the draft to the page: not spaces, not hyphens, not
/// accents drawn as a glyph of their own (TeX draws "ï" as a diaeresis and a dotless i; the
/// accent is skipped and the letter under it is matched by [`fold`]).
fn counts(c: char) -> bool {
    !c.is_whitespace()
        && c != '-'
        && c != '\u{AD}'
        && !matches!(c, '\u{A8}' | '\u{AF}' | '\u{B4}' | '\u{B8}' | '\u{2C6}'..='\u{2DD}' | '\u{300}'..='\u{36F}')
}

/// A line break inside a paragraph (Shift+Enter): U+2028 LINE SEPARATOR.
pub const LINE_BREAK: &str = "\u{2028}";

/// Ligature characters written out as the letters they stand for ("\u{FB03}" as "ffi"). Fonts
/// from TeX draw one glyph for several letters and the file's text may name that glyph with the
/// ligature character; the page's text layer and the draft must use the same letters.
pub fn expand_ligatures(text: &str) -> String {
    if !text.chars().any(|c| ('\u{FB00}'..='\u{FB06}').contains(&c)) {
        return text.to_string();
    }
    text.chars()
        .map(|c| match c {
            '\u{FB00}' => "ff".to_string(),
            '\u{FB01}' => "fi".to_string(),
            '\u{FB02}' => "fl".to_string(),
            '\u{FB03}' => "ffi".to_string(),
            '\u{FB04}' => "ffl".to_string(),
            '\u{FB05}' | '\u{FB06}' => "st".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// A character reduced to what it is compared as when matching the draft to the page: the
/// dotless i is an i and a Latin-1 accented letter is its plain letter, so "ï" matches a layer
/// that lists the diaeresis apart and the dotless i.
fn fold(c: char) -> char {
    match c {
        '\u{131}' => 'i',
        'À'..='Å' => 'A',
        'Ç' => 'C',
        'È'..='Ë' => 'E',
        'Ì'..='Ï' => 'I',
        'Ñ' => 'N',
        'Ò'..='Ö' | 'Ø' => 'O',
        'Ù'..='Ü' => 'U',
        'Ý' => 'Y',
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        c => c,
    }
}

/// How a letter looks: what the formatting row changes. Sizes are in points on the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub script: pdfcraft_engine::TextScript,
    pub render_mode: pdfcraft_engine::TextRenderMode,
    /// Stroke colour for outlined text (RGB 0–1).
    pub stroke_color: [f64; 3],
    /// Stroke line width in points for outlined text.
    pub stroke_width: f64,
    /// RGB, each 0 to 1.
    pub color: [f64; 3],
    pub size: f64,
    /// Explicit standard font family override (Helvetica / Times / Courier).
    pub family: Option<pdfcraft_engine::FontFamily>,
    /// Explicit page/document font resource override (from `text_editor_fonts` / `RegisterTextFont`).
    pub resource: Option<String>,
    /// Extra character spacing in points (PDF `Tc`).
    pub char_spacing: f64,
    /// Horizontal scaling in percent (PDF `Tz`; 100.0 is normal).
    pub scale: f64,
}

impl Default for Format {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            script: pdfcraft_engine::TextScript::Normal,
            render_mode: pdfcraft_engine::TextRenderMode::Fill,
            stroke_color: [0.0; 3],
            stroke_width: 0.5,
            color: [0.0; 3],
            size: 12.0,
            family: None,
            resource: None,
            char_spacing: 0.0,
            scale: 100.0,
        }
    }
}

/// Smallest and largest font sizes, in points.
pub const MIN_SIZE: f64 = 1.0;
pub const MAX_SIZE: f64 = 500.0;

/// Step size in points for Indent / Outdent commands (0.25 in = 18 pt).
pub const INDENT_STEP_PT: f64 = 18.0;

/// A change from the formatting row, for the selected text or caret.
#[derive(Clone, Debug, PartialEq)]
pub enum FormatChange {
    /// Bold on, or off when all of the selection (or caret) is bold already.
    Bold,
    /// Italic on, or off when all of the selection (or caret) is italic already.
    Italic,
    /// Underline on, or off when all of the selection (or caret) is underlined already.
    Underline,
    /// Strikethrough on, or off when all of the selection (or caret) is struck through already.
    Strikethrough,
    /// Bold, italic, underline and strikethrough all off.
    ClearFormatting,
    /// Superscript on, or back to normal when already superscript.
    Superscript,
    /// Subscript on, or back to normal when already subscript.
    Subscript,
    /// Text rendering mode (Fill, Stroke, FillStroke).
    RenderMode(pdfcraft_engine::TextRenderMode),
    /// Stroke colour for outlined text (RGB 0–1).
    StrokeColor([f64; 3]),
    /// Stroke line width in points for outlined text.
    StrokeWidth(f64),
    Color([f64; 3]),
    /// Relative size step (`-1.0`, `1.0`).
    Size(f64),
    /// Exact font size in points (e.g. `11.5`, `14.0`, `24.0`).
    FontSize(f64),
    /// Explicit standard font family (`Some`), or keep source font (`None`).
    FontFamily(Option<pdfcraft_engine::FontFamily>),
    /// Explicit page/document font resource name.
    FontResource(String),
    Align(pdfcraft_engine::TextAlign),
    LineSpacing(f64),
    CharSpacing(f64),
    WordSpacing(f64),
    SpaceAfter(f64),
    Indent,
    Outdent,
    HorizontalScale(f64),
    ToggleBulletList,
    ToggleNumberedList,
    /// Give the letters a look copied from other text ("Copy formatting").
    Paint(Box<Paint>),
}

/// The look "Copy formatting" carries from one text to another.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub color: [f64; 3],
    pub size: f64,
    /// A standard font to change to. With `resource` also `None`, the text keeps its font.
    pub family: Option<pdfcraft_engine::FontFamily>,
    /// A font of the target page to change to.
    pub resource: Option<String>,
}

impl FormatChange {
    /// Whether this is about whole paragraphs, not letters.
    pub fn is_for_paragraphs(&self) -> bool {
        matches!(
            self,
            Self::Align(_)
                | Self::LineSpacing(_)
                | Self::WordSpacing(_)
                | Self::SpaceAfter(_)
                | Self::Indent
                | Self::Outdent
        )
    }
}

/// The combined style shown on the formatting bar for the current selection or caret.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub script: pdfcraft_engine::TextScript,
    pub render_mode: pdfcraft_engine::TextRenderMode,
    pub stroke_color: [f64; 3],
    pub stroke_width: f64,
    pub color: [f64; 3],
    pub size: f64,
    pub family: Option<pdfcraft_engine::FontFamily>,
    pub resource: Option<String>,
    pub align: Option<pdfcraft_engine::TextAlign>,
    pub line_spacing: Option<f64>,
    pub char_spacing: f64,
    pub word_spacing: f64,
    pub space_after: f64,
    pub indent: f64,
    pub scale: f64,
    pub bullet_list: bool,
    pub numbered_list: bool,
}

impl Default for ActiveStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            script: pdfcraft_engine::TextScript::Normal,
            render_mode: pdfcraft_engine::TextRenderMode::Fill,
            stroke_color: [0.0; 3],
            stroke_width: 0.5,
            color: [0.0; 3],
            size: 12.0,
            family: None,
            resource: None,
            align: None,
            line_spacing: None,
            char_spacing: 0.0,
            word_spacing: 0.0,
            space_after: 0.0,
            indent: 0.0,
            scale: 100.0,
            bullet_list: false,
            numbered_list: false,
        }
    }
}

/// Result of applying a [`FormatChange`] to a [`Draft`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatOutcome {
    /// Draft text or committed formatting changed: rewrite in engine.
    ChangedText,
    /// Only pending caret formatting changed: update toolbar immediately, no engine write yet.
    ChangedPending,
    /// Nothing changed.
    NoOp,
}

/// A run of the draft whose look differs from what the engine draws unasked: the fields that
/// differ, the rest `None`. Byte offsets in the draft.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleRange {
    pub range: Range<usize>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
    pub script: Option<pdfcraft_engine::TextScript>,
    pub render_mode: Option<pdfcraft_engine::TextRenderMode>,
    pub stroke_color: Option<[f64; 3]>,
    pub stroke_width: Option<f64>,
    pub color: Option<[f64; 3]>,
    pub size: Option<f64>,
    pub family: Option<(pdfcraft_engine::FontFamily, bool, bool)>,
    pub resource: Option<String>,
    pub char_spacing: Option<f64>,
    pub scale: Option<f64>,
}

/// Paragraph-level block formatting overrides carried by a [`Draft`] and passed into `BlockStyle`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ParagraphFormat {
    pub align: Option<pdfcraft_engine::TextAlign>,
    pub line_spacing: Option<f64>,
    pub word_spacing: Option<f64>,
    pub space_after: Option<f64>,
    pub indent: Option<f64>,
    pub rotation: Option<f64>,
    /// The last empty row of the text hangs, or no longer does (`None`: as the page has it): an
    /// item whose bullet or number was taken away, its text in line with the other items' text.
    pub blank_hang: Option<bool>,
}

/// The text being typed, the cursor and selection in it (byte offsets on character
/// boundaries), and how each character looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub text: String,
    pub cursor: usize,
    /// The other end of the selection, while text is selected.
    pub anchor: Option<usize>,
    /// How each character looks now, one per character.
    formats: Vec<Format>,
    /// How the engine draws each character when given no formatting: its own run's style
    /// (a typed letter takes the run of the letter before it).
    original: Vec<Format>,
    /// Default format used when `text` is empty (e.g. a brand-new text box).
    base: Format,
    /// Pending character format toggled at the caret with no selection (MS Word style):
    /// inherited by the next typed characters, cleared whenever the caret moves.
    pub pending: Option<Format>,
    /// The cursor stands at the start of a row that a split word continues on (the draft has
    /// the word whole, the page draws "al-" and "ternative"): the byte offset it stands at when
    /// it got there by Home, Down or a click on that row, so it is drawn there and not at the
    /// end of the row above, which is the same offset.
    pub row_start: Option<usize>,
    /// Paragraph-level alignment override, if changed.
    pub align: Option<pdfcraft_engine::TextAlign>,
    /// How the page already sets the paragraph (centred, justified), when it is not left-aligned:
    /// what the alignment buttons show while `align` is not set, and choosing it changes nothing.
    pub shown_align: Option<pdfcraft_engine::TextAlign>,
    /// Justify was chosen in a step already on the page: it is said again with an indent only,
    /// which the engine would otherwise set ragged.
    justify_chosen: bool,
    /// Paragraph-level line spacing multiplier override (e.g. 1.0, 1.15, 1.5, 2.0).
    pub line_spacing: Option<f64>,
    /// Paragraph-level word spacing in points (PDF `Tw`).
    pub word_spacing: Option<f64>,
    /// Extra vertical gap in points inserted after explicit `\n` paragraph breaks.
    pub space_after: Option<f64>,
    /// Horizontal left-indent offset in points.
    pub indent: Option<f64>,
    /// Counterclockwise block rotation angle in degrees.
    pub rotation: Option<f64>,
    /// Whether the page has the paragraph's last empty row hanging (see [`ParagraphFormat::blank_hang`]),
    /// and what a step since then made of it (`None`: it stays as the page has it).
    pub page_hang: bool,
    /// Where the body's left margin stands on the page (x, in points), when the paragraph is a
    /// list item: the place of an item's empty last row once the second Backspace took it out of
    /// the list. `None` when the page offers none.
    pub body_margin: Option<f64>,
    pub blank_hang: Option<bool>,
    original_align: Option<pdfcraft_engine::TextAlign>,
    original_line_spacing: Option<f64>,
    original_word_spacing: Option<f64>,
    original_space_after: Option<f64>,
    original_indent: Option<f64>,
    original_rotation: Option<f64>,
}

/// `at`, a byte place in `text` kept from another moment (a caret before an undo, a place in
/// the paragraph as it was), moved back to the start of the letter it falls in, and to the end of
/// the text at most. Cutting the text at a place inside a letter of more than one byte (”, ğ, ı)
/// ended the program.
pub fn letter_start(text: &str, at: usize) -> usize {
    text.floor_char_boundary(at.min(text.len()))
}

impl Draft {
    /// Puts the caret at `cursor` and the selection's other end at `anchor` (none: no
    /// selection), each at the start of the letter it falls in (see [`letter_start`]).
    pub fn put_caret(&mut self, cursor: usize, anchor: Option<usize>) {
        self.cursor = letter_start(&self.text, cursor);
        self.anchor = anchor.map(|a| letter_start(&self.text, a));
    }

    /// A draft of `text`, each character looking as `formats` says (one per character; missing
    /// ones copy the last).
    pub fn new(text: String, mut formats: Vec<Format>) -> Self {
        let count = text.chars().count();
        let last = formats.last().cloned().unwrap_or_default();
        formats.resize(count, last.clone());
        Self {
            text,
            cursor: 0,
            anchor: None,
            original: formats.clone(),
            formats,
            base: last,
            pending: None,
            row_start: None,
            align: None,
            shown_align: None,
            justify_chosen: false,
            line_spacing: None,
            word_spacing: None,
            space_after: None,
            indent: None,
            rotation: None,
            page_hang: false,
            body_margin: None,
            blank_hang: None,
            original_align: None,
            original_line_spacing: None,
            original_word_spacing: None,
            original_space_after: None,
            original_indent: None,
            original_rotation: None,
        }
    }

    /// An empty draft for a brand-new text box starting with `base` format.
    pub fn empty(base: Format) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            anchor: None,
            formats: Vec::new(),
            original: Vec::new(),
            base,
            pending: None,
            row_start: None,
            align: None,
            shown_align: None,
            justify_chosen: false,
            line_spacing: None,
            word_spacing: None,
            space_after: None,
            indent: None,
            rotation: None,
            page_hang: false,
            body_margin: None,
            blank_hang: None,
            original_align: None,
            original_line_spacing: None,
            original_word_spacing: None,
            original_space_after: None,
            original_indent: None,
            original_rotation: None,
        }
    }

    /// Snapshot of paragraph-level formatting overrides for `BlockStyle`.
    pub fn paragraph_format(&self) -> ParagraphFormat {
        ParagraphFormat {
            align: self.align,
            line_spacing: self.line_spacing,
            word_spacing: self.word_spacing,
            space_after: self.space_after,
            indent: self.indent,
            rotation: self.rotation,
            blank_hang: self.blank_hang,
        }
    }

    /// Whether the cursor stands on the paragraph's last empty row and that row hangs: an item
    /// whose marker was taken away, the caret where the other items' text starts.
    pub fn on_hanging_row(&self) -> bool {
        self.blank_hang.unwrap_or(self.page_hang)
            && self.text.ends_with('\n')
            && self.cursor == self.text.len()
            && self.selection().is_none()
    }

    /// Where the body's left margin is, when the cursor stands on the last empty row of a list
    /// item that no longer hangs (the second Backspace on an empty item): what is typed there is
    /// a plain paragraph at that margin.
    pub fn margin_row(&self) -> Option<f64> {
        (!self.on_hanging_row()
            && self.text.ends_with('\n')
            && self.cursor == self.text.len()
            && self.selection().is_none()
            && Self::list_prefix_len(&self.text).is_some())
        .then_some(self.body_margin)
        .flatten()
    }

    /// Takes over another paragraph's formatting, as the next paragraph typed after it.
    pub fn set_paragraph_format(&mut self, format: ParagraphFormat) {
        self.align = format.align;
        self.line_spacing = format.line_spacing;
        self.word_spacing = format.word_spacing;
        self.space_after = format.space_after;
        self.indent = format.indent;
        self.rotation = format.rotation;
    }

    /// Whether a paragraph format for the cursor's or the selected lines would also reach lines
    /// that are not meant: the text has others besides blank ones.
    pub fn has_other_lines(&self) -> bool {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let (start, _) = self.line_bounds(range.start);
        let (_, end) = self.line_bounds(range.end);
        !self.text[..start].trim().is_empty() || !self.text[end..].trim().is_empty()
    }

    /// When the cursor is on an empty line with nothing but such lines after it: how many line
    /// ends there are between it and the last line with text.
    pub fn on_trailing_empty_line(&self) -> Option<usize> {
        let before = &self.text[..self.cursor];
        let written = before.trim_end();
        let breaks = before[written.len()..].matches('\n').count();
        (breaks > 0 && !written.is_empty() && self.text[self.cursor..].trim().is_empty())
            .then_some(breaks)
    }

    /// The character number of byte offset `at`.
    fn index(&self, at: usize) -> usize {
        self.text[..at].chars().count()
    }

    /// The selected bytes, when anything is selected.
    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|&a| a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|r| &self.text[r])
    }

    /// Per-character formats of the currently selected text, for rich copy/paste.
    pub fn selected_formats(&self) -> Option<Vec<Format>> {
        let range = self.selection()?;
        let (from, to) = (self.index(range.start), self.index(range.end));
        Some(self.formats[from..to].to_vec())
    }

    /// Formats of all characters in the draft (one per `char`).
    pub fn char_formats(&self) -> &[Format] {
        &self.formats
    }

    /// Takes the looks the letters have now as the ones the engine draws them with.
    pub fn rebase_looks(&mut self) {
        self.original = self.formats.clone();
    }

    /// Says "justified" with an indent, when that was chosen earlier.
    fn say_justify(&mut self) {
        if self.justify_chosen && self.align.is_none() {
            self.align = Some(pdfcraft_engine::TextAlign::Justify);
        }
    }

    /// Whether the engine places the paragraph from the column's margins (centred, or set to
    /// the right) and not from where it stands now.
    pub fn set_from_column(&self) -> bool {
        use pdfcraft_engine::TextAlign;
        matches!(
            self.align.or(self.shown_align),
            Some(TextAlign::Center | TextAlign::Right)
        )
    }

    /// The paragraph on the page now has the draft's alignment and indent. Set to the left or
    /// justified, the indent is a move from where the paragraph stands: sent again with the
    /// next step it moved it once more, so each press of Indent went further than the one
    /// before. Centred or right-hand, it is counted from the margins and stays. The alignment is now
    /// what the page shows: taken for the one the paragraph opened with, Justify on a
    /// justified paragraph set to the left changed nothing.
    pub fn rebase_paragraph(&mut self) {
        if !self.set_from_column() {
            self.indent = None;
        }
        self.shown_align = self.align.or(self.shown_align);
        // Sent again, "left" or "justified" had the engine set a paragraph indented deep into
        // its column back at the margin with the next bold or typed letter.
        use pdfcraft_engine::TextAlign;
        if self.align.is_some() {
            self.justify_chosen = self.align == Some(TextAlign::Justify);
        }
        if !self.set_from_column() {
            self.align = None;
        }
    }

    /// Clears any pending zero-selection formatting (called whenever the caret moves).
    pub fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// The look most of the paragraph's letters (spaces apart) have.
    pub fn dominant_format(&self) -> Option<Format> {
        let mut counts: Vec<(&Format, usize)> = Vec::new();
        for (c, f) in self.text.chars().zip(&self.formats) {
            if c.is_whitespace() {
                continue;
            }
            match counts.iter_mut().find(|(g, _)| *g == f) {
                Some((_, n)) => *n += 1,
                None => counts.push((f, 1)),
            }
        }
        counts
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(f, _)| f.clone())
    }

    /// The effective character format at the caret (taking `pending` into account).
    pub fn caret_format(&self) -> Format {
        if let Some(pending) = &self.pending {
            return pending.clone();
        }
        let at = self.index(self.cursor);
        let like = at.checked_sub(1).unwrap_or(at);
        self.formats
            .get(like)
            .cloned()
            .unwrap_or_else(|| self.base.clone())
    }

    /// Runs `step` (a cursor move) and selects from where the selection started (or the cursor
    /// was) to where the cursor ends up.
    pub fn extend(&mut self, step: impl FnOnce(&mut Self)) {
        self.pending = None;
        let anchor = self.anchor.take().unwrap_or(self.cursor);
        step(self);
        self.anchor = (anchor != self.cursor).then_some(anchor);
    }

    /// Removes the selected text. Returns whether anything was selected.
    fn delete_selection(&mut self) -> bool {
        let Some(range) = self.selection() else {
            self.anchor = None;
            return false;
        };
        let (from, to) = (self.index(range.start), self.index(range.end));
        self.formats.drain(from..to);
        self.original.drain(from..to);
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
        true
    }

    /// Types `s` at the cursor, in place of the selection. Uses pending caret formatting when
    /// set; otherwise new letters look like the letter before them (the one after, at the start).
    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        let at = self.index(self.cursor);
        let like = at.checked_sub(1).unwrap_or(at);
        let (surrounding, original) = match (self.formats.get(like), self.original.get(like)) {
            (Some(f), Some(o)) => (f.clone(), o.clone()),
            _ => (self.base.clone(), self.base.clone()),
        };
        let format = self.pending.take().unwrap_or(surrounding);
        let count = s.chars().count();
        self.formats
            .splice(at..at, std::iter::repeat_n(format, count));
        self.original
            .splice(at..at, std::iter::repeat_n(original, count));
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    /// Inserts `s` at the cursor (replacing any selection) using explicit per-character formats
    /// (for rich paste).
    pub fn insert_formatted(&mut self, s: &str, formats: &[Format]) {
        if formats.len() != s.chars().count() {
            self.insert(s);
            return;
        }
        self.delete_selection();
        self.pending = None;
        let at = self.index(self.cursor);
        let like = at.checked_sub(1).unwrap_or(at);
        let original = self
            .original
            .get(like)
            .cloned()
            .unwrap_or_else(|| self.base.clone());
        let count = formats.len();
        self.formats.splice(at..at, formats.iter().cloned());
        self.original
            .splice(at..at, std::iter::repeat_n(original, count));
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    /// Replaces byte `range` with `replacement`, inheriting the format of the start of `range`.
    pub fn replace_range_text(&mut self, range: Range<usize>, replacement: &str) {
        if range.start > range.end || range.end > self.text.len() {
            return;
        }
        self.anchor = Some(range.start);
        self.cursor = range.end;
        let fmt = self
            .formats
            .get(self.index(range.start))
            .cloned()
            .unwrap_or_else(|| self.base.clone());
        let orig = self
            .original
            .get(self.index(range.start))
            .cloned()
            .unwrap_or_else(|| self.base.clone());
        self.delete_selection();
        self.pending = None;
        let at = self.index(self.cursor);
        let count = replacement.chars().count();
        self.formats.splice(at..at, std::iter::repeat_n(fmt, count));
        self.original
            .splice(at..at, std::iter::repeat_n(orig, count));
        self.text.insert_str(self.cursor, replacement);
        self.cursor += replacement.len();
    }

    /// Removes the selection, or else the character before the cursor. Returns whether anything
    /// changed.
    pub fn backspace(&mut self) -> bool {
        self.pending = None;
        if self.delete_selection() {
            return true;
        }
        let Some(c) = self.text[..self.cursor].chars().next_back() else {
            return false;
        };
        self.cursor -= c.len_utf8();
        let at = self.index(self.cursor);
        self.formats.remove(at);
        self.original.remove(at);
        self.text.remove(self.cursor);
        true
    }

    /// Smart Backspace: deletes a list marker (`• ` or `1. `) cleanly in one step when the
    /// cursor stands right after an empty marker; otherwise normal [`Self::backspace`].
    pub fn backspace_smart(&mut self) -> bool {
        if self.selection().is_some() {
            return self.backspace();
        }
        let (line_start, line_end) = self.line_bounds(self.cursor);
        // In or right after an item's bullet or number (also before it, on the paragraph's first
        // line): the marker goes and the text stays, as an item that is no item any more.
        if let Some((indent_len, marker_len)) = parse_list_prefix(&self.text[line_start..line_end])
            && self.cursor <= line_start + indent_len + marker_len
            && (self.cursor > line_start || line_start == 0)
        {
            self.remove_bytes(line_start + indent_len..line_start + indent_len + marker_len);
            self.pending = None;
            return true;
        }
        self.backspace()
    }

    /// Whether the cursor is in or before the bullet or number that starts the paragraph (one
    /// line): Backspace there takes the marker away before it joins the paragraph to the one
    /// above.
    pub fn in_list_marker(&self) -> bool {
        !self.text.contains('\n')
            && Self::list_prefix_len(&self.text).is_some_and(|prefix| self.cursor <= prefix)
    }

    /// Removes the selection, or else the character after the cursor. Returns whether anything
    /// changed.
    pub fn delete(&mut self) -> bool {
        self.pending = None;
        if self.delete_selection() {
            return true;
        }
        if self.cursor >= self.text.len() {
            return false;
        }
        let at = self.index(self.cursor);
        self.formats.remove(at);
        self.original.remove(at);
        self.text.remove(self.cursor);
        true
    }

    /// `Enter`: inserts a hard line break `\n`. On a bulleted (`• `) or numbered (`1. `) line,
    /// continues the list automatically (incrementing numbers); if the current list item is
    /// empty, removes its marker to end the list — just like MS Word.
    pub fn insert_newline(&mut self) {
        self.delete_selection();
        let (line_start, line_end) = self.line_bounds(self.cursor);
        let line = &self.text[line_start..line_end];
        if let Some((indent_len, marker_len)) = parse_list_prefix(line) {
            let prefix_end = line_start + indent_len + marker_len;
            let content_after = &self.text[prefix_end..line_end];
            if content_after.trim().is_empty() && self.cursor >= prefix_end {
                // Empty list line: remove the marker (and indent) to terminate the list.
                self.remove_bytes(line_start..line_end);
                self.pending = None;
                return;
            }
            // Enter inside the marker or right before the item's text splits after the marker,
            // and the spaces where the line breaks do not start the next item.
            self.cursor = self.cursor.max(prefix_end);
            let spaces = self.text[self.cursor..]
                .bytes()
                .take_while(|&b| b == b' ')
                .count();
            if spaces > 0 && self.cursor + spaces < line_end {
                self.remove_bytes(self.cursor..self.cursor + spaces);
            }
            let indent = self.text[line_start..line_start + indent_len].to_owned();
            let marker = &self.text[line_start + indent_len..prefix_end];
            let next_marker = next_list_marker(marker);
            let insertion = format!("\n{indent}{next_marker}");
            self.insert(&insertion);
            return;
        }
        self.insert("\n");
    }

    /// Whether the paragraph's first line is an item of a numbered list (`Some(true)`), of a
    /// bulleted one (`Some(false)`), or of no list.
    pub fn list_kind(&self) -> Option<bool> {
        let line_end = self.text.find('\n').unwrap_or(self.text.len());
        let (indent, marker) = parse_list_prefix(&self.text[..line_end])?;
        Some(!starts_with_bullet(&self.text[indent..indent + marker]))
    }

    /// Gives the paragraph's first line the list marker `marker` (a bullet or a number with its
    /// point and space) in place of the one it has, or none with `None`. The text stays; the
    /// cursor and the selection's end keep their letters.
    pub fn set_list_marker(&mut self, marker: Option<&str>) {
        let line_end = self.text.find('\n').unwrap_or(self.text.len());
        let existing = parse_list_prefix(&self.text[..line_end]);
        let indent = existing.map_or_else(
            || self.text.bytes().take_while(|&b| b == b' ').count(),
            |(indent, _)| indent,
        );
        if let Some((_, marker_len)) = existing {
            self.remove_bytes_keep_positions(indent..indent + marker_len);
        }
        if let Some(marker) = marker {
            self.insert_bytes_at(indent, marker);
            let moved = |at: usize| if at >= indent { at + marker.len() } else { at };
            self.anchor = self.anchor.map(moved);
            self.cursor = moved(self.cursor);
        }
    }

    /// The length in bytes of the list marker (with the spaces before it) that starts the
    /// paragraph when Enter would continue its list: the paragraph is one line, has a bullet or
    /// number, and has text after it. `None` otherwise (for an item with no text Enter ends the
    /// list instead).
    pub fn list_item_with_text(&self) -> Option<usize> {
        if self.text.contains('\n') {
            return None;
        }
        let (indent, marker) = parse_list_prefix(&self.text)?;
        (!self.text[indent + marker..].trim().is_empty()).then_some(indent + marker)
    }

    /// The number of the numbered-list item the paragraph is (`3` for "3. Three"), if it is one.
    pub fn list_number(&self) -> Option<u32> {
        let (indent, marker) = parse_list_prefix(&self.text)?;
        let marker = &self.text[indent..indent + marker];
        marker
            .strip_suffix(marker_gap(marker))?
            .strip_suffix('.')?
            .parse()
            .ok()
    }

    /// The paragraph's number changed to `number`, the rest of it as it was. `None` if it is
    /// no item of a numbered list.
    pub fn renumbered(&self, number: u32) -> Option<Self> {
        self.list_number()?;
        let (indent, marker) = parse_list_prefix(&self.text)?;
        let gap = marker_gap(&self.text[indent..indent + marker]);
        let mut renumbered = self.clone();
        renumbered.replace_range_text(indent..indent + marker, &format!("{number}.{gap}"));
        renumbered.anchor = None;
        renumbered.cursor = 0;
        Some(renumbered)
    }

    /// The length in bytes of the list marker that starts `text`, if it has one.
    pub fn list_prefix_len(text: &str) -> Option<usize> {
        parse_list_prefix(text).map(|(indent, marker)| indent + marker)
    }

    /// `Shift+Enter`: a line break inside the paragraph (U+2028 LINE SEPARATOR), not a line end:
    /// the rest goes on the next row of the same paragraph, at its pitch, without a paragraph's
    /// gap or indent and without list auto-continuation. The engine reads it back as a `\n`
    /// inside the one paragraph.
    pub fn insert_soft_newline(&mut self) {
        self.insert(LINE_BREAK);
    }

    /// `Tab` / `Shift+Tab`: indents or outdents list lines (4 spaces) or multi-line selections;
    /// on a normal single line, `Tab` inserts 4 spaces (which the PDF engine preserves intact)
    /// and `Shift+Tab` outdents up to 4 leading spaces.
    pub fn tab(&mut self, shift: bool) -> bool {
        const INDENT: &str = "    ";
        if !shift {
            if let Some(sel) = self.selection()
                && self.text[sel.clone()].contains('\n')
            {
                return self.indent_lines_in(sel, true);
            }
            let (line_start, line_end) = self.line_bounds(self.cursor);
            if parse_list_prefix(&self.text[line_start..line_end]).is_some() {
                return self.indent_lines_in(line_start..line_end, true);
            }
            self.insert(INDENT);
            true
        } else {
            let range = self.selection().unwrap_or(self.cursor..self.cursor);
            self.indent_lines_in(range, false)
        }
    }

    /// Indents (`add == true`) or outdents (`add == false`) every `\n`-line overlapping `range`.
    fn indent_lines_in(&mut self, range: Range<usize>, add: bool) -> bool {
        const INDENT: &str = "    ";
        let starts = self.covered_line_starts(range);
        let mut changed = false;
        // Modify from the last line backwards so earlier byte offsets stay valid.
        for line_start in starts.into_iter().rev() {
            if add {
                self.insert_bytes_at(line_start, INDENT);
                if self.cursor >= line_start {
                    self.cursor += INDENT.len();
                }
                if let Some(anchor) = self.anchor.as_mut()
                    && *anchor >= line_start
                {
                    *anchor += INDENT.len();
                }
                changed = true;
            } else {
                let tail = &self.text[line_start..];
                let drop_bytes = if tail.starts_with('\t') {
                    1
                } else {
                    tail.bytes().take(4).take_while(|&b| b == b' ').count()
                };
                if drop_bytes > 0 {
                    self.remove_bytes_keep_positions(line_start..line_start + drop_bytes);
                    changed = true;
                }
            }
        }
        changed
    }

    /// One character left; with a selection, to its start.
    pub fn left(&mut self) {
        self.pending = None;
        if let Some(range) = self.selection() {
            self.anchor = None;
            self.cursor = range.start;
        } else if let Some(c) = self.text[..self.cursor].chars().next_back() {
            self.cursor -= c.len_utf8();
        }
    }

    /// One character right; with a selection, to its end.
    pub fn right(&mut self) {
        self.pending = None;
        if let Some(range) = self.selection() {
            self.anchor = None;
            self.cursor = range.end;
        } else if let Some(c) = self.text[self.cursor..].chars().next() {
            self.cursor += c.len_utf8();
        }
    }

    /// Moves cursor one word to the left (`Ctrl+Left`).
    pub fn word_left(&mut self) {
        self.pending = None;
        self.cursor = self.prev_word_boundary(self.cursor);
    }

    /// Moves cursor one word to the right (`Ctrl+Right`).
    pub fn word_right(&mut self) {
        self.pending = None;
        self.cursor = self.next_word_boundary(self.cursor);
    }

    /// Deletes the selection or the word before the cursor (`Ctrl+Backspace`).
    pub fn delete_word_left(&mut self) -> bool {
        self.pending = None;
        if self.delete_selection() {
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let target = self.prev_word_boundary(self.cursor);
        self.remove_bytes(target..self.cursor);
        true
    }

    /// Deletes the selection or the word after the cursor (`Ctrl+Delete`).
    pub fn delete_word_right(&mut self) -> bool {
        self.pending = None;
        if self.delete_selection() {
            return true;
        }
        if self.cursor >= self.text.len() {
            return false;
        }
        let target = self.next_word_boundary(self.cursor);
        self.remove_bytes(self.cursor..target);
        true
    }

    /// Moves cursor to the start of the paragraph.
    #[cfg(test)]
    pub fn home_paragraph(&mut self) {
        self.pending = None;
        self.cursor = 0;
    }

    /// Moves cursor to the end of the paragraph.
    #[cfg(test)]
    pub fn end_paragraph(&mut self) {
        self.pending = None;
        self.cursor = self.text.len();
    }

    /// Selects the entire paragraph (e.g. triple-click).
    pub fn select_all(&mut self) {
        self.pending = None;
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    fn prev_word_boundary(&self, at: usize) -> usize {
        let mut pos = at;
        // If immediately after a newline, cross that single newline.
        if self.text[..pos].ends_with('\n') {
            return pos - 1;
        }
        // Skip horizontal whitespace backwards (stop at newline).
        while let Some(c) = self.text[..pos].chars().next_back() {
            if c == '\n' || !c.is_whitespace() {
                break;
            }
            pos -= c.len_utf8();
        }
        if pos == 0 {
            return 0;
        }
        let first = self.text[..pos].chars().next_back().expect("non-empty");
        if first == '\n' {
            return pos;
        }
        let is_word = is_word_char(first);
        while let Some(c) = self.text[..pos].chars().next_back() {
            if c.is_whitespace() || is_word_char(c) != is_word {
                break;
            }
            pos -= c.len_utf8();
        }
        pos
    }

    fn next_word_boundary(&self, at: usize) -> usize {
        let mut pos = at;
        if self.text[pos..].starts_with('\n') {
            return pos + 1;
        }
        if let Some(first) = self.text[pos..].chars().next() {
            if !first.is_whitespace() {
                let is_word = is_word_char(first);
                while let Some(c) = self.text[pos..].chars().next() {
                    if c.is_whitespace() || is_word_char(c) != is_word {
                        break;
                    }
                    pos += c.len_utf8();
                }
            }
            // Skip horizontal whitespace forward so cursor lands at the start of the next word.
            while let Some(c) = self.text[pos..].chars().next() {
                if c == '\n' || !c.is_whitespace() {
                    break;
                }
                pos += c.len_utf8();
            }
        }
        pos
    }

    /// Selects the word at byte offset `at` (letters and digits, with apostrophes inside); a
    /// character that is not part of a word is selected on its own (at the end, the last one).
    pub fn select_word(&mut self, at: usize) {
        self.pending = None;
        let after = self.text[at..].chars().next();
        let before = self.text[..at].chars().next_back();
        let (start, end) = if after.is_some_and(is_word_char) || before.is_some_and(is_word_char) {
            let start = self.text[..at]
                .char_indices()
                .rev()
                .take_while(|&(_, c)| is_word_char(c))
                .last()
                .map_or(at, |(i, _)| i);
            let end = self.text[at..]
                .char_indices()
                .find(|&(_, c)| !is_word_char(c))
                .map_or(self.text.len(), |(i, _)| at + i);
            (start, end)
        } else {
            match (after, before) {
                (Some(c), _) => (at, at + c.len_utf8()),
                (None, Some(c)) => (at - c.len_utf8(), at),
                (None, None) => (at, at),
            }
        };
        self.anchor = Some(start);
        self.cursor = end;
    }

    /// The characters of the bytes `range` that show something (spaces left out), as their
    /// formats.
    pub fn formats_in(&self, range: Range<usize>) -> Vec<Format> {
        let start = range.start;
        let Some(text) = self.text.get(range) else {
            return Vec::new();
        };
        let first = self.index(start);
        text.chars()
            .zip(self.formats.get(first..).unwrap_or_default())
            .filter(|(c, _)| !c.is_whitespace())
            .map(|(_, f)| f.clone())
            .collect()
    }

    /// Whether all of the selection is bold, and whether all of it is italic.
    #[cfg(test)]
    pub fn selection_style(&self) -> Option<(bool, bool)> {
        let formats = self.formats_in(self.selection()?);
        (!formats.is_empty()).then(|| {
            (
                formats.iter().all(|f| f.bold),
                formats.iter().all(|f| f.italic),
            )
        })
    }

    /// Complete active style at the selection or caret (for toolbar state).
    pub fn active_style(&self) -> ActiveStyle {
        let (line_start, line_end) = self.line_bounds(self.cursor);
        let line = &self.text[line_start..line_end];
        let (bullet_list, numbered_list) = match parse_list_prefix(line) {
            Some((indent, marker_len)) => {
                let marker = &line[indent..indent + marker_len];
                (starts_with_bullet(marker), !starts_with_bullet(marker))
            }
            None => (false, false),
        };
        if let Some(range) = self.selection() {
            let formats = self.formats_in(range);
            if let Some(first) = formats.first() {
                let family = formats
                    .iter()
                    .all(|f| f.family == first.family)
                    .then_some(first.family)
                    .flatten();
                let resource = formats
                    .iter()
                    .all(|f| f.resource == first.resource)
                    .then(|| first.resource.clone())
                    .flatten();
                let script = if formats
                    .iter()
                    .all(|f| f.script == pdfcraft_engine::TextScript::Superscript)
                {
                    pdfcraft_engine::TextScript::Superscript
                } else if formats
                    .iter()
                    .all(|f| f.script == pdfcraft_engine::TextScript::Subscript)
                {
                    pdfcraft_engine::TextScript::Subscript
                } else {
                    pdfcraft_engine::TextScript::Normal
                };
                return ActiveStyle {
                    bold: formats.iter().all(|f| f.bold),
                    italic: formats.iter().all(|f| f.italic),
                    underline: formats.iter().all(|f| f.underline),
                    strikethrough: formats.iter().all(|f| f.strikethrough),
                    script,
                    render_mode: first.render_mode,
                    stroke_color: first.stroke_color,
                    stroke_width: first.stroke_width,
                    color: first.color,
                    size: first.size,
                    family,
                    resource,
                    align: self.align.or(self.shown_align),
                    line_spacing: self.line_spacing,
                    char_spacing: first.char_spacing,
                    word_spacing: self.word_spacing.unwrap_or(0.0),
                    space_after: self.space_after.unwrap_or(0.0),
                    indent: self.indent.unwrap_or(0.0),
                    scale: first.scale,
                    bullet_list,
                    numbered_list,
                };
            }
        }
        let caret = self.caret_format();
        ActiveStyle {
            bold: caret.bold,
            italic: caret.italic,
            underline: caret.underline,
            strikethrough: caret.strikethrough,
            script: caret.script,
            render_mode: caret.render_mode,
            stroke_color: caret.stroke_color,
            stroke_width: caret.stroke_width,
            color: caret.color,
            size: caret.size,
            family: caret.family,
            resource: caret.resource,
            align: self.align.or(self.shown_align),
            line_spacing: self.line_spacing,
            char_spacing: caret.char_spacing,
            word_spacing: self.word_spacing.unwrap_or(0.0),
            space_after: self.space_after.unwrap_or(0.0),
            indent: self.indent.unwrap_or(0.0),
            scale: caret.scale,
            bullet_list,
            numbered_list,
        }
    }

    /// Changes how the selected text looks. Returns whether committed draft text/style changed.
    #[cfg(test)]
    pub fn format(&mut self, change: FormatChange) -> bool {
        self.format_or_pending(&change) == FormatOutcome::ChangedText
    }

    /// Applies `change` to the selection, paragraph, or pending caret format.
    pub fn format_or_pending(&mut self, change: &FormatChange) -> FormatOutcome {
        match change {
            FormatChange::Align(a) => {
                // The alignment the page already has is no change: it takes an earlier choice back.
                if self.shown_align == Some(*a) {
                    let changed = self.align.is_some_and(|other| other != *a);
                    if changed {
                        self.align = None;
                    }
                    return if changed {
                        FormatOutcome::ChangedText
                    } else {
                        FormatOutcome::NoOp
                    };
                }
                self.align = Some(*a);
                return FormatOutcome::ChangedText;
            }
            FormatChange::LineSpacing(ls) => {
                self.line_spacing = Some(ls.clamp(0.5, 4.0));
                return FormatOutcome::ChangedText;
            }
            FormatChange::WordSpacing(tw) => {
                self.word_spacing = Some(tw.clamp(-20.0, 100.0));
                return FormatOutcome::ChangedText;
            }
            FormatChange::SpaceAfter(sa) => {
                self.space_after = Some(sa.clamp(0.0, 200.0));
                return FormatOutcome::ChangedText;
            }
            FormatChange::Indent => {
                self.say_justify();
                let next = (self.indent.unwrap_or(0.0) + INDENT_STEP_PT).clamp(-144.0, 360.0);
                self.indent = Some(next);
                return FormatOutcome::ChangedText;
            }
            FormatChange::Outdent => {
                self.say_justify();
                let next = (self.indent.unwrap_or(0.0) - INDENT_STEP_PT).clamp(-144.0, 360.0);
                self.indent = Some(next);
                return FormatOutcome::ChangedText;
            }
            FormatChange::ToggleBulletList => {
                self.toggle_list(false);
                return FormatOutcome::ChangedText;
            }
            FormatChange::ToggleNumberedList => {
                self.toggle_list(true);
                return FormatOutcome::ChangedText;
            }
            _ => {}
        }
        if let Some(range) = self.selection() {
            let formats = self.formats_in(range.clone());
            if formats.is_empty() {
                return FormatOutcome::NoOp;
            }
            let toggles = FormatToggles {
                all_bold: formats.iter().all(|f| f.bold),
                all_italic: formats.iter().all(|f| f.italic),
                all_underline: formats.iter().all(|f| f.underline),
                all_strike: formats.iter().all(|f| f.strikethrough),
                all_super: formats
                    .iter()
                    .all(|f| f.script == pdfcraft_engine::TextScript::Superscript),
                all_sub: formats
                    .iter()
                    .all(|f| f.script == pdfcraft_engine::TextScript::Subscript),
            };
            self.format_range_with(range, change, toggles);
            self.pending = None;
            FormatOutcome::ChangedText
        } else {
            let mut next = self.caret_format();
            let toggles = FormatToggles {
                all_bold: next.bold,
                all_italic: next.italic,
                all_underline: next.underline,
                all_strike: next.strikethrough,
                all_super: next.script == pdfcraft_engine::TextScript::Superscript,
                all_sub: next.script == pdfcraft_engine::TextScript::Subscript,
            };
            apply_char_format(&mut next, change, toggles);
            self.pending = Some(next);
            FormatOutcome::ChangedPending
        }
    }

    /// Full range formatter accepting combined toggle state across paragraphs (used by `Span::format`).
    pub fn format_range_with(
        &mut self,
        range: Range<usize>,
        change: &FormatChange,
        toggles: FormatToggles,
    ) {
        match change {
            FormatChange::Align(a) => {
                self.align = Some(*a);
                return;
            }
            FormatChange::LineSpacing(ls) => {
                self.line_spacing = Some(ls.clamp(0.5, 4.0));
                return;
            }
            FormatChange::WordSpacing(tw) => {
                self.word_spacing = Some(tw.clamp(-20.0, 100.0));
                return;
            }
            FormatChange::SpaceAfter(sa) => {
                self.space_after = Some(sa.clamp(0.0, 200.0));
                return;
            }
            FormatChange::Indent => {
                let next = (self.indent.unwrap_or(0.0) + INDENT_STEP_PT).clamp(-144.0, 360.0);
                self.indent = Some(next);
                return;
            }
            FormatChange::Outdent => {
                let next = (self.indent.unwrap_or(0.0) - INDENT_STEP_PT).clamp(-144.0, 360.0);
                self.indent = Some(next);
                return;
            }
            FormatChange::ToggleBulletList => {
                self.toggle_list(false);
                return;
            }
            FormatChange::ToggleNumberedList => {
                self.toggle_list(true);
                return;
            }
            _ => {}
        }
        let (from, to) = (self.index(range.start), self.index(range.end));
        for f in &mut self.formats[from..to] {
            apply_char_format(f, change, toggles);
        }
    }

    /// Toggles bullet (`• `) or numbered (`1. `, `2. `, …) prefixes on all lines covered by the
    /// selection (or the current line when nothing is selected).
    fn toggle_list(&mut self, numbered: bool) {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let starts = self.covered_line_starts(range);
        if starts.is_empty() {
            return;
        }
        let all_same_kind = starts.iter().all(|&ls| {
            let le = self.text[ls..]
                .find('\n')
                .map_or(self.text.len(), |i| ls + i);
            match parse_list_prefix(&self.text[ls..le]) {
                Some((indent, marker_len)) => {
                    let is_bullet =
                        starts_with_bullet(&self.text[ls + indent..ls + indent + marker_len]);
                    is_bullet != numbered
                }
                None => false,
            }
        });
        for (idx, line_start) in starts.into_iter().enumerate().rev() {
            let line_end = self.text[line_start..]
                .find('\n')
                .map_or(self.text.len(), |i| line_start + i);
            let existing = parse_list_prefix(&self.text[line_start..line_end]);
            if all_same_kind {
                if let Some((indent, marker_len)) = existing {
                    self.remove_bytes_keep_positions(
                        line_start + indent..line_start + indent + marker_len,
                    );
                }
            } else {
                let indent = match existing {
                    Some((indent, marker_len)) => {
                        self.remove_bytes_keep_positions(
                            line_start + indent..line_start + indent + marker_len,
                        );
                        indent
                    }
                    None => self.text[line_start..line_end]
                        .bytes()
                        .take_while(|&b| b == b' ')
                        .count(),
                };
                let prefix = if numbered {
                    format!("{}. ", idx + 1)
                } else {
                    "• ".to_owned()
                };
                let insert_at = line_start + indent;
                self.insert_bytes_at(insert_at, &prefix);
                if self.cursor >= insert_at {
                    self.cursor += prefix.len();
                }
                if let Some(anchor) = self.anchor.as_mut()
                    && *anchor >= insert_at
                {
                    *anchor += prefix.len();
                }
            }
        }
    }

    fn line_bounds(&self, at: usize) -> (usize, usize) {
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |i| at + i);
        (start, end)
    }

    fn covered_line_starts(&self, range: Range<usize>) -> Vec<usize> {
        let first = self.text[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let mut starts = vec![first];
        let mut scan = first;
        while scan < range.end {
            match self.text[scan..range.end].find('\n') {
                Some(rel) => {
                    let next = scan + rel + 1;
                    if next <= range.end {
                        starts.push(next);
                    }
                    scan = next;
                }
                None => break,
            }
        }
        starts
    }

    fn insert_bytes_at(&mut self, at: usize, s: &str) {
        let idx = self.index(at);
        let like = idx.min(self.formats.len().saturating_sub(1));
        let (fmt, orig) = match (self.formats.get(like), self.original.get(like)) {
            (Some(f), Some(o)) => (f.clone(), o.clone()),
            _ => (self.base.clone(), self.base.clone()),
        };
        let count = s.chars().count();
        self.formats
            .splice(idx..idx, std::iter::repeat_n(fmt, count));
        self.original
            .splice(idx..idx, std::iter::repeat_n(orig, count));
        self.text.insert_str(at, s);
    }

    fn remove_bytes(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let (from, to) = (self.index(range.start), self.index(range.end));
        self.formats.drain(from..to);
        self.original.drain(from..to);
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
    }

    fn remove_bytes_keep_positions(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let (from, to) = (self.index(range.start), self.index(range.end));
        let len = range.end - range.start;
        self.formats.drain(from..to);
        self.original.drain(from..to);
        self.text.replace_range(range.clone(), "");
        let adjust = |pos: usize| {
            if pos >= range.end {
                pos - len
            } else if pos > range.start {
                range.start
            } else {
                pos
            }
        };
        let new_cursor = adjust(self.cursor);
        let new_anchor = self.anchor.map(adjust);
        self.cursor = new_cursor;
        self.anchor = new_anchor;
    }

    /// This paragraph up to byte `at`, followed by `other` from its byte `from` on: two
    /// paragraphs joined into this one. The letters taken from `other` keep their own look. The
    /// cursor stands where the two meet.
    pub fn joined(&self, at: usize, other: &Self, from: usize) -> Self {
        let mut joined = self.clone();
        let keep = self.index(at);
        joined.text.truncate(at);
        joined.formats.truncate(keep);
        joined.original.truncate(keep);
        // Unasked, the engine draws letters put here like the letter before them (the first
        // letter, at the start).
        let base = self
            .original
            .get(keep.saturating_sub(1))
            .cloned()
            .unwrap_or_default();
        let skip = other.index(from);
        joined.text.push_str(&other.text[from..]);
        // The letters taken from `other` keep their own look, as in Google Docs (checked there
        // 2026-12-19: a plain item joined onto a bold line stays plain, the line stays bold).
        // Their `original` is the letter before them, so the change to their look is sent.
        let taken = other.formats[skip..].to_vec();
        joined.formats.extend(taken);
        joined
            .original
            .extend(std::iter::repeat_n(base, other.formats.len() - skip));
        joined.cursor = at;
        joined.anchor = None;
        joined.pending = None;
        joined
    }

    /// Whether paragraph-level alignment, spacing, indent or rotation changed.
    pub fn has_block_style_changes(&self) -> bool {
        self.align != self.original_align
            || self.line_spacing != self.original_line_spacing
            || self.word_spacing != self.original_word_spacing
            || self.space_after != self.original_space_after
            || self.indent != self.original_indent
            || self.rotation != self.original_rotation
            || self.blank_hang.is_some()
    }

    /// The runs whose look differs from what the engine draws unasked, for its paragraph edit.
    pub fn ranges(&self) -> Vec<StyleRange> {
        let mut out: Vec<StyleRange> = Vec::new();
        for ((at, c), (f, o)) in self
            .text
            .char_indices()
            .zip(self.formats.iter().zip(&self.original))
        {
            let resource = if f.resource != o.resource {
                f.resource.clone()
            } else {
                None
            };
            let family = match (f.family, &resource) {
                (Some(fam), None)
                    if f.family != o.family || f.bold != o.bold || f.italic != o.italic =>
                {
                    Some((fam, f.bold, f.italic))
                }
                _ => None,
            };
            let bold =
                (family.is_none() && resource.is_none() && f.bold != o.bold).then_some(f.bold);
            let italic = (family.is_none() && resource.is_none() && f.italic != o.italic)
                .then_some(f.italic);
            let underline = (f.underline != o.underline).then_some(f.underline);
            let strikethrough = (f.strikethrough != o.strikethrough).then_some(f.strikethrough);
            let script = (f.script != o.script).then_some(f.script);
            let render_mode = (f.render_mode != o.render_mode).then_some(f.render_mode);
            let stroke_active = f.render_mode != pdfcraft_engine::TextRenderMode::Fill;
            let stroke_color = (stroke_active
                && (f.stroke_color != o.stroke_color || render_mode.is_some()))
            .then_some(f.stroke_color);
            let stroke_width = (stroke_active
                && ((f.stroke_width - o.stroke_width).abs() > 0.01 || render_mode.is_some()))
            .then_some(f.stroke_width);
            let color = (f.color != o.color).then_some(f.color);
            let size = ((f.size - o.size).abs() > 0.01).then_some(f.size);
            let char_spacing =
                ((f.char_spacing - o.char_spacing).abs() > 0.01).then_some(f.char_spacing);
            let scale = ((f.scale - o.scale).abs() > 0.01).then_some(f.scale);

            if bold.is_none()
                && italic.is_none()
                && underline.is_none()
                && strikethrough.is_none()
                && script.is_none()
                && render_mode.is_none()
                && stroke_color.is_none()
                && stroke_width.is_none()
                && color.is_none()
                && size.is_none()
                && family.is_none()
                && resource.is_none()
                && char_spacing.is_none()
                && scale.is_none()
            {
                continue;
            }
            let run = StyleRange {
                range: at..at + c.len_utf8(),
                bold,
                italic,
                underline,
                strikethrough,
                script,
                render_mode,
                stroke_color,
                stroke_width,
                color,
                size,
                family,
                resource,
                char_spacing,
                scale,
            };
            if let Some(last) = out.last_mut()
                && last.range.end == at
                && last.bold == run.bold
                && last.italic == run.italic
                && last.underline == run.underline
                && last.strikethrough == run.strikethrough
                && last.script == run.script
                && last.render_mode == run.render_mode
                && last.stroke_color == run.stroke_color
                && last.stroke_width == run.stroke_width
                && last.color == run.color
                && last.size == run.size
                && last.family == run.family
                && last.resource == run.resource
                && last.char_spacing == run.char_spacing
                && last.scale == run.scale
            {
                last.range.end = run.range.end;
                continue;
            }
            out.push(run);
        }
        out
    }

    /// Whether the two drafts have the same text and formatting (the cursor, selection and
    /// pending caret style may differ).
    pub fn same_content(&self, other: &Self) -> bool {
        self.text == other.text
            && self.formats == other.formats
            && self.align == other.align
            && self.line_spacing == other.line_spacing
            && self.word_spacing == other.word_spacing
            && self.space_after == other.space_after
            && self.indent == other.indent
            && self.rotation == other.rotation
            && self.blank_hang == other.blank_hang
    }

    /// Whether the two drafts have a different number of line breaks (Enter or Shift+Enter
    /// typed, or one taken away): the engine then lays the paragraph out afresh.
    pub fn breaks_differ(&self, other: &Self) -> bool {
        let breaks = |d: &Self| {
            d.text
                .chars()
                .filter(|&c| c == '\n' || LINE_BREAK.contains(c))
                .count()
        };
        breaks(self) != breaks(other)
    }

    /// Byte offsets of the characters that count, in order.
    fn counted(&self) -> Vec<(usize, char)> {
        self.text
            .char_indices()
            .filter(|&(_, c)| counts(c))
            .collect()
    }
}

/// Combined toggle states across a selection (used by `Draft` and `Span`).
#[derive(Clone, Copy, Debug, Default)]
pub struct FormatToggles {
    pub all_bold: bool,
    pub all_italic: bool,
    pub all_underline: bool,
    pub all_strike: bool,
    pub all_super: bool,
    pub all_sub: bool,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\'' || c == '\u{2019}'
}

fn apply_char_format(f: &mut Format, change: &FormatChange, toggles: FormatToggles) {
    match change {
        FormatChange::Bold => f.bold = !toggles.all_bold,
        FormatChange::Italic => f.italic = !toggles.all_italic,
        FormatChange::Underline => f.underline = !toggles.all_underline,
        FormatChange::Strikethrough => f.strikethrough = !toggles.all_strike,
        FormatChange::ClearFormatting => {
            f.bold = false;
            f.italic = false;
            f.underline = false;
            f.strikethrough = false;
        }
        FormatChange::Superscript => {
            f.script = if toggles.all_super {
                pdfcraft_engine::TextScript::Normal
            } else {
                pdfcraft_engine::TextScript::Superscript
            };
        }
        FormatChange::Subscript => {
            f.script = if toggles.all_sub {
                pdfcraft_engine::TextScript::Normal
            } else {
                pdfcraft_engine::TextScript::Subscript
            };
        }
        FormatChange::RenderMode(mode) => f.render_mode = *mode,
        FormatChange::StrokeColor(color) => f.stroke_color = *color,
        FormatChange::StrokeWidth(width) => f.stroke_width = width.clamp(0.1, 12.0),
        FormatChange::Color(color) => f.color = *color,
        FormatChange::Size(step) => f.size = (f.size.round() + step).clamp(MIN_SIZE, MAX_SIZE),
        FormatChange::FontSize(size) => f.size = size.clamp(MIN_SIZE, MAX_SIZE),
        FormatChange::FontFamily(family) => {
            f.family = *family;
            f.resource = None;
        }
        FormatChange::FontResource(res) => {
            f.resource = Some(res.clone());
            f.family = None;
        }
        FormatChange::CharSpacing(tc) => f.char_spacing = tc.clamp(-50.0, 100.0),
        FormatChange::HorizontalScale(tz) => f.scale = tz.clamp(25.0, 400.0),
        FormatChange::Align(_)
        | FormatChange::LineSpacing(_)
        | FormatChange::WordSpacing(_)
        | FormatChange::SpaceAfter(_)
        | FormatChange::Indent
        | FormatChange::Outdent
        | FormatChange::ToggleBulletList
        | FormatChange::ToggleNumberedList => {}
        FormatChange::Paint(paint) => {
            f.bold = paint.bold;
            f.italic = paint.italic;
            f.underline = paint.underline;
            f.strikethrough = paint.strikethrough;
            f.color = paint.color;
            f.size = paint.size.clamp(MIN_SIZE, MAX_SIZE);
            if paint.resource.is_some() {
                f.resource.clone_from(&paint.resource);
                f.family = None;
            } else if paint.family.is_some() {
                f.family = paint.family;
                f.resource = None;
            }
        }
    }
}

/// Whether `text` starts with a sign that opens a list item: a bullet, or the arrow textbooks
/// set in its place (the engine's `bullet_sign`).
pub fn starts_with_bullet(text: &str) -> bool {
    text.starts_with(['•', '➡'])
}

/// Parses a leading list prefix (`{spaces}• `, `{spaces}➡ ` or `{spaces}{digits}. `) on a single line.
/// Returns `(indent_bytes, marker_bytes)`.
fn parse_list_prefix(line: &str) -> Option<(usize, usize)> {
    let indent = line.bytes().take_while(|&b| b == b' ').count();
    let rest = &line[indent..];
    // A tab after the marker, as books set their items ("•\tText", "2.\tText"), as well as a
    // space: with only the space, an item of a book lit no list button.
    if let Some(after) = rest
        .strip_prefix(['•', '➡'])
        .and_then(|r| r.strip_prefix([' ', '\t']))
    {
        let marker_len = rest.len() - after.len();
        return Some((indent, marker_len));
    }
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && digits <= 4
        && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(".\t"))
    {
        return Some((indent, digits + 2));
    }
    None
}

/// The space or tab a list marker ends with.
fn marker_gap(marker: &str) -> &'static str {
    if marker.ends_with('\t') { "\t" } else { " " }
}

/// Produces the marker for the next line after `marker` (`• ` -> `• `, `1. ` -> `2. `).
fn next_list_marker(marker: &str) -> String {
    let gap = marker_gap(marker);
    if let Some(num_str) = marker.strip_suffix(gap).and_then(|m| m.strip_suffix('.'))
        && let Ok(n) = num_str.parse::<u32>()
    {
        return format!("{}.{gap}", n.saturating_add(1));
    }
    marker.to_owned()
}

/// What each character of `draft` has of the paragraph's runs (see [`formats_from_runs`]):
/// `runs` gives byte ranges of `editor_text` and what they have, such as a look or a font.
pub fn looks_from_runs<T: Clone + Default>(
    draft: &str,
    editor_text: &str,
    runs: &[(Range<usize>, T)],
) -> Vec<T> {
    // Runs in order, none over another (as a paragraph's rows give them): the run of a place is
    // found by halving, the same one the search below finds. Searched run by run for each
    // letter, a pasted paragraph of 500 000 letters in 5 000 rows took 1.5 s each time.
    let ordered = runs.windows(2).all(|w| w[0].0.end <= w[1].0.start);
    let look = |at: usize| {
        if ordered {
            let before = runs.partition_point(|(r, _)| r.start <= at);
            return before
                .checked_sub(1)
                .and_then(|i| runs.get(i))
                .or(runs.first())
                .map(|(_, f)| f.clone());
        }
        runs.iter()
            .find(|(r, _)| r.contains(&at))
            .or_else(|| runs.iter().rev().find(|(r, _)| r.start <= at))
            .or(runs.first())
            .map(|(_, f)| f.clone())
    };
    // A ligature character of the editor's text stands for several letters of the draft.
    let mut source = editor_text
        .char_indices()
        .filter(|&(_, c)| counts(c))
        .flat_map(|(at, c)| {
            let n = expand_ligatures(c.encode_utf8(&mut [0; 4])).chars().count();
            std::iter::repeat_n(look(at), n)
        });
    let mut out: Vec<Option<T>> = draft
        .chars()
        .map(|c| {
            if counts(c) {
                source.next().flatten()
            } else {
                None
            }
        })
        .collect();
    // Spaces and hyphens look like the character before them (the first ones like the one after).
    let first = out.iter().flatten().next().cloned().unwrap_or_default();
    let mut last = first;
    for f in &mut out {
        match f {
            Some(f) => last = f.clone(),
            None => *f = Some(last.clone()),
        }
    }
    out.into_iter().map(Option::unwrap_or_default).collect()
}

/// How each character of `draft` looks, from the paragraph's runs: `runs` gives byte ranges of
/// `editor_text` (the same words as the draft, with other line breaks) and their look. The two
/// texts are matched by their counted characters; the others look like the character before.
pub fn formats_from_runs(
    draft: &str,
    editor_text: &str,
    runs: &[(Range<usize>, Format)],
) -> Vec<Format> {
    let mut out = looks_from_runs(draft, editor_text, runs);
    // A gap is underlined or struck through only between two words that both are.
    let mut next: Option<(bool, bool)> = None;
    for (c, f) in draft.chars().rev().zip(out.iter_mut().rev()) {
        if !c.is_whitespace() {
            next = Some((f.underline, f.strikethrough));
        } else if let Some((underline, strikethrough)) = next {
            f.underline &= underline;
            f.strikethrough &= strikethrough;
        }
    }
    out
}

/// The family name in a PDF font's name, for finding the font among the system's: the subset tag
/// and the style after a hyphen or comma go ("ABCDEF+OpenSans-Bold" is "OpenSans", which the
/// system's font lookup matches to "Open Sans", ignoring spaces).
pub fn font_family(base_font: &str) -> String {
    let name = match base_font.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => rest,
        _ => base_font,
    };
    let family = name.split(['-', ',']).next().unwrap_or(name);
    ["PSMT", "MT", "PS"]
        .iter()
        .find_map(|end| family.strip_suffix(end).filter(|f| !f.is_empty()))
        .unwrap_or(family)
        .to_string()
}

/// A font family as people write it: PDF names have no spaces ("TimesNewRoman" is "Times New
/// Roman").
pub fn readable_font(family: &str) -> String {
    let mut name = String::new();
    let mut before = ' ';
    for c in family.chars() {
        if c.is_uppercase() && before.is_lowercase() {
            name.push(' ');
        }
        name.push(c);
        before = c;
    }
    name
}

/// Where a cursor sits relative to the matched letters.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Before(usize),
    After(usize),
}

/// Which way a paragraph's rows run on the page.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Turn {
    /// Left to right, the rows one under the other.
    #[default]
    Upright,
    /// Bottom to top (the page's text turned a quarter left), the rows going right.
    Up,
    /// Top to bottom, the rows going left.
    Down,
}

impl Turn {
    /// The way most letters follow the one before them on their row.
    fn of(letters: &[Letter]) -> Self {
        let centre = |l: &Letter| ((l.rect[0] + l.rect[2]) / 2.0, (l.rect[1] + l.rect[3]) / 2.0);
        let (mut along_x, mut along_y) = (0.0, 0.0);
        for pair in letters.windows(2).filter(|p| p[0].line == p[1].line) {
            let (a, b) = (centre(&pair[0]), centre(&pair[1]));
            along_x += b.0 - a.0;
            along_y += b.1 - a.1;
        }
        if f64::abs(along_x) >= f64::abs(along_y) {
            Turn::Upright
        } else if along_y < 0.0 {
            Turn::Up
        } else {
            Turn::Down
        }
    }

    /// A point of the page in the paragraph's own frame, where its rows run left to right.
    fn point(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Turn::Upright => (x, y),
            Turn::Up => (-y, x),
            Turn::Down => (y, -x),
        }
    }

    /// A point of the paragraph's frame on the page.
    fn back(self, u: f64, v: f64) -> (f64, f64) {
        match self {
            Turn::Upright => (u, v),
            Turn::Up => (v, -u),
            Turn::Down => (-v, u),
        }
    }

    fn rect(self, r: [f64; 4], to: fn(Self, f64, f64) -> (f64, f64)) -> [f64; 4] {
        let (a, b) = (to(self, r[0], r[1]), to(self, r[2], r[3]));
        [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
    }
}

/// The width the cursor gives a space typed after letter `l` at the end of a row, where no
/// letter after it tells the real one.
fn space_after(l: &Letter) -> f64 {
    (l.rect[3] - l.rect[1]) * 0.25
}

/// Whether the word at `word` of `text` is still being written by typing that has reached
/// `cursor`: the cursor is inside it or at its end, or after an apostrophe or hyphen that the
/// next letter makes part of it.
pub fn being_written(text: &str, word: &Range<usize>, cursor: usize) -> bool {
    word.start < cursor
        && (cursor <= word.end
            || text[word.end..cursor]
                .chars()
                .all(|c| matches!(c, '\'' | '\u{2019}' | '-')))
}

/// Where the bytes `range` of `new` are in `old`, the text before one change in one place:
/// `None` when the change reaches into them.
pub fn unchanged_range(old: &str, new: &str, range: &Range<usize>) -> Option<Range<usize>> {
    let same = |(a, b): &(char, char)| a == b;
    let width = |(c, _): (char, char)| c.len_utf8();
    let before: usize = old
        .chars()
        .zip(new.chars())
        .take_while(same)
        .map(width)
        .sum();
    if range.end <= before {
        return Some(range.clone());
    }
    let (old_rest, new_rest) = (old[before..].chars().rev(), new[before..].chars().rev());
    let after: usize = old_rest.zip(new_rest).take_while(same).map(width).sum();
    (range.start >= new.len() - after).then(|| {
        let from_end = |at: usize| old.len() - (new.len() - at);
        from_end(range.start)..from_end(range.end)
    })
}

/// What a step up or down did: whether it moved to another line, and the x it aimed for.
#[derive(Clone, Copy, Debug)]
pub struct Vertical {
    pub moved: bool,
    pub x: Option<f64>,
}

impl Vertical {
    /// A step of a paragraph whose letters are not known: it cannot tell its lines, so it
    /// counts as one that reached the paragraph's edge.
    pub fn unplaced(goal: Option<f64>) -> Self {
        Self {
            moved: false,
            x: goal,
        }
    }
}

/// How far (in points) a letter's middle may lie outside the paragraph's box and still be
/// looked at first by [`Placement::find_across`].
const ACROSS_SLACK: f64 = 3.0;

/// The draft's characters found on the page: `letters[i]` shows the draft's i-th counted
/// character.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placement {
    pub letters: Vec<Letter>,
    /// The boxes of the spaces and hyphens drawn right after a letter on its row, in order, each
    /// with that letter's number in `letters`: they tell the cursor's place at a row's end.
    tails: Vec<(usize, [f64; 4], bool)>,
    /// How many line ends the draft these letters show has before each of them, since the
    /// letter before it.
    breaks: Vec<usize>,
    /// Which way the rows run. The places asked of a turned paragraph are worked out in its own
    /// frame ([`Placement::upright`]) and turned back.
    pub turn: Turn,
}

impl Placement {
    /// Finds the draft on the page. Where it appears more than once, the copy whose first
    /// letter is nearest `near_y` wins. `None` when the page does not show the draft.
    ///
    /// The text layer orders letters by reading lines, so a line of the paragraph that lies on
    /// top of other text (a paragraph that grew over the one below) can be filed elsewhere. The
    /// draft is therefore taken in pieces: each time the longest run of it found on the page,
    /// the one nearest the previous piece when there are several. A piece shorter than
    /// [`MIN_PIECE`] letters (unless it ends the draft) counts as not found: it could be any
    /// letter anywhere.
    pub fn find(page: &[Letter], draft: &Draft, near_y: f64) -> Option<Self> {
        let want: Vec<char> = draft.counted().into_iter().map(|(_, c)| fold(c)).collect();
        if want.is_empty() {
            return None;
        }
        let (places, shown): (Vec<usize>, Vec<&Letter>) = page
            .iter()
            .enumerate()
            .filter(|(_, l)| counts(l.ch))
            .unzip();
        let mut letters = Vec::with_capacity(want.len());
        let mut tails = Vec::new();
        let mut near = near_y;
        let mut pieces = 0;
        while letters.len() < want.len() {
            let rest = &want[letters.len()..];
            // (length, distance, start) of the best run so far.
            let mut best: Option<(usize, f64, usize)> = None;
            for start in 0..shown.len() {
                let length = shown[start..]
                    .iter()
                    .zip(rest)
                    .take_while(|(l, c)| fold(l.ch) == **c)
                    .count();
                if length == 0 {
                    continue;
                }
                let distance = (shown[start].rect[1] - near).abs();
                let better =
                    best.is_none_or(|(l, d, _)| length > l || (length == l && distance < d));
                if better {
                    best = Some((length, distance, start));
                }
            }
            let (length, _, start) = best?;
            pieces += 1;
            if (length < MIN_PIECE && length < rest.len()) || pieces > MAX_PIECES {
                return None;
            }
            for i in start..start + length {
                let l = shown[i];
                let tail = page[places[i] + 1..]
                    .iter()
                    .take_while(|t| t.line == l.line && (t.ch.is_whitespace() || t.ch == '-'));
                tails.extend(tail.map(|t| (letters.len(), t.rect, t.ch == '-')));
                letters.push(l.clone());
            }
            near = shown[start + length - 1].rect[1];
        }
        let turn = Turn::of(&letters);
        let mut from = 0;
        let mut breaks = Vec::with_capacity(letters.len());
        for (at, _) in draft.counted() {
            breaks.push(draft.text[from..at].matches('\n').count());
            from = at;
        }
        Some(Self {
            letters,
            tails,
            breaks,
            turn,
        })
    }

    /// Like [`Placement::find`], looking first only at the letters between `across` (the left
    /// and right edges of the paragraph's box, in points), and on the whole page when it is
    /// not found there. Table cells side by side share their rows in the text layer, so a
    /// copy of the paragraph's text could run from one cell into the next: a double or triple
    /// click in one cell showed its selection partly in the cell beside it.
    pub fn find_across(
        page: &[Letter],
        draft: &Draft,
        across: Option<(f64, f64)>,
        near_y: f64,
    ) -> Option<Self> {
        if let Some((left, right)) = across {
            let inside: Vec<Letter> = page
                .iter()
                .filter(|l| {
                    let middle = (l.rect[0] + l.rect[2]) / 2.0;
                    middle >= left.min(right) - ACROSS_SLACK
                        && middle <= left.max(right) + ACROSS_SLACK
                })
                .cloned()
                .collect();
            if let Some(found) = Self::find(&inside, draft, near_y) {
                return Some(found);
            }
        }
        Self::find(page, draft, near_y)
    }

    /// The same paragraph in its own frame, where its rows run left to right.
    fn upright(&self) -> Self {
        let letters = self.letters.iter().map(|l| Letter {
            rect: self.turn.rect(l.rect, Turn::point),
            ..l.clone()
        });
        let tails = self.tails.iter();
        Self {
            letters: letters.collect(),
            tails: tails
                .map(|&(i, rect, hyphen)| (i, self.turn.rect(rect, Turn::point), hyphen))
                .collect(),
            breaks: self.breaks.clone(),
            turn: Turn::Upright,
        }
    }

    /// The cursor as a thin line on the page, `[x0, y0, x1, y1]`: upright for upright text, lying
    /// for turned text.
    pub fn caret(&self, draft: &Draft) -> Option<[f64; 4]> {
        let (x, top, bottom) = self.upright().cursor(draft)?;
        Some(self.turn.rect([x, top, x, bottom], Turn::back))
    }

    /// Whether (x, y) is on the paragraph: inside the box around its letters, widened by half
    /// a line.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let Some(first) = self.letters.first() else {
            return false;
        };
        let mut b = first.rect;
        for l in &self.letters {
            b = [
                b[0].min(l.rect[0]),
                b[1].min(l.rect[1]),
                b[2].max(l.rect[2]),
                b[3].max(l.rect[3]),
            ];
        }
        let slack = (first.rect[3] - first.rect[1]) / 2.0;
        x >= b[0] - slack && x <= b[2] + slack && y >= b[1] - slack && y <= b[3] + slack
    }

    /// Top of the paragraph on the page.
    pub fn top(&self) -> f64 {
        self.letters.first().map_or(0.0, |l| l.rect[1])
    }

    /// The distance from one line to the next, in points: from two rows of letters, or else
    /// from the letters' size.
    fn line_step(&self, draft: &Draft) -> f64 {
        let n = self.letters.windows(2).position(|pair| {
            pair[0].line != pair[1].line && pair[1].rect[1] - pair[0].rect[1] > 1.0
        });
        match n {
            Some(n) => self.step_after(draft, n),
            None => self.usual_step(draft),
        }
    }

    /// The distance from one line to the next that the letters' size and the draft's line
    /// spacing give.
    fn usual_step(&self, draft: &Draft) -> f64 {
        self.letters.first().map_or(15.0, |l| {
            let size = l.rect[3] - l.rect[1];
            size * draft.line_spacing.unwrap_or(1.2) + draft.space_after.unwrap_or(0.0)
        })
    }

    /// The distance from one line to the next between letter `n` and the one after it, which is
    /// on a lower row. The draft they show can have empty lines between them, which the page may
    /// have left out: as many are counted as bring the distance nearest the usual one.
    fn step_after(&self, draft: &Draft, n: usize) -> f64 {
        let breaks = self.breaks.get(n + 1).copied().unwrap_or(1);
        let dy = self.letters[n + 1].rect[1] - self.letters[n].rect[1];
        let usual = self.usual_step(draft);
        let off = |step: &f64| (step / usual).ln().abs();
        (1..=breaks.max(1))
            .map(|lines| dy / lines as f64)
            .min_by(|a, b| off(a).total_cmp(&off(b)))
            .unwrap_or(dy)
    }

    /// Top and bottom of the empty line at byte `at` of the draft: between the rows of letters
    /// above and below it, or as many lines from the only one there is.
    fn empty_line(&self, draft: &Draft, at: usize) -> Option<(f64, f64)> {
        let counted = draft.counted();
        let next = counted.partition_point(|&(i, _)| i < at);
        let breaks = |from: usize, to: usize| draft.text[from..to].matches('\n').count() as f64;
        // How many lines below the letter before it, and above the letter after it.
        let above = next.checked_sub(1).map(|n| (n, breaks(counted[n].0, at)));
        let below = counted.get(next).map(|&(i, _)| (next, breaks(at, i)));
        let last = self.letters.len().checked_sub(1)?;
        let (from, lines, step) = match (above, below) {
            (Some((a, up)), _) => {
                let shown = self.letters.get(a + 1);
                let lower = shown.is_some_and(|b| b.rect[1] - self.letters[a].rect[1] > 1.0);
                let step = if lower {
                    self.step_after(draft, a)
                } else {
                    self.line_step(draft)
                };
                (a.min(last), up, step)
            }
            (None, Some((b, down))) => (b.min(last), -down, self.line_step(draft)),
            (None, None) => return None,
        };
        let from = self.letters[from].rect;
        let dy = lines * step;
        Some((from[1] + dy, from[3] + dy))
    }

    /// How far in from the paragraph's left edge the text of its first line starts, when the
    /// paragraph opens with a bullet or a number: where the text of the other items stands.
    /// Worked out in the paragraph's own frame, so only for upright text.
    pub fn hang(&self, draft: &Draft) -> Option<f64> {
        if self.turn != Turn::Upright {
            return None;
        }
        let prefix = Draft::list_prefix_len(&draft.text)?;
        let counted = draft.counted();
        let first = self.letters.first()?;
        let text = self
            .letters
            .get(counted.partition_point(|&(at, _)| at < prefix))?;
        let hang = text.rect[0] - first.rect[0];
        (text.line == first.line && hang > 0.5).then_some(hang)
    }

    /// Leftmost x edge of the paragraph's letters.
    fn left_edge(&self) -> f64 {
        self.letters
            .iter()
            .map(|l| l.rect[0])
            .fold(f64::INFINITY, f64::min)
    }

    /// Which letter the cursor stands beside. Where a word is split across two rows, the
    /// offset between them is the end of the upper row and the start of the lower; the cursor
    /// that reached it at the lower row's start (`Draft::row_start`) stands before that row's
    /// first letter.
    fn side(&self, draft: &Draft) -> Option<Side> {
        let side = self.side_of_offset(draft)?;
        if let Side::After(i) = side
            && draft.row_start == Some(draft.cursor)
            && let (Some(this), Some(next)) = (self.letters.get(i), self.letters.get(i + 1))
            && next.line != this.line
            && draft
                .counted()
                .get(i + 1)
                .is_some_and(|&(at, _)| at == draft.cursor)
        {
            return Some(Side::Before(i + 1));
        }
        Some(side)
    }

    fn side_of_offset(&self, draft: &Draft) -> Option<Side> {
        let counted = draft.counted();
        let before = counted.partition_point(|&(at, _)| at < draft.cursor);
        let typed_space = draft.text[..draft.cursor]
            .chars()
            .next_back()
            .is_some_and(|c| !counts(c));
        // If there is a newline between the cursor and the next counted character, stay on the
        // line before that newline (e.g. a trailing space before '\n').
        let newline_before_next = counted
            .get(before)
            .is_some_and(|&(next_at, _)| draft.text[draft.cursor..next_at].contains('\n'));
        // Between two spaces, or a hyphen and a space: not yet at the next word.
        let space_next = draft.text[draft.cursor..]
            .chars()
            .next()
            .is_some_and(|c| !counts(c));
        // In the spaces a row starts with after a line break: on that row, not at the end of
        // the one above.
        let row_lead = draft.text[..draft.cursor]
            .chars()
            .rev()
            .find(|c| !c.is_whitespace() || *c == '\n')
            == Some('\n');
        if row_lead && before < counted.len() && !newline_before_next {
            return Some(Side::Before(before));
        }
        if before > 0
            && (!typed_space || before == counted.len() || newline_before_next || space_next)
        {
            Some(Side::After(before - 1))
        } else if before < counted.len() {
            Some(Side::Before(before))
        } else {
            None
        }
    }

    /// The cursor as a line on the page: x, top and bottom, in points. While the page still
    /// shows an older, shorter draft (the engine has not drawn the letters typed since), a cursor
    /// past its letters stands after the last one. Also positions the cursor on blank `\n` lines.
    pub fn cursor(&self, draft: &Draft) -> Option<(f64, f64, f64)> {
        if self.letters.is_empty() {
            return None;
        }
        let (line_start, line_end) = draft.line_bounds(draft.cursor);
        let on_blank_nl_line = !draft.text[line_start..line_end].chars().any(counts)
            && (line_start > 0 || line_end < draft.text.len());
        if on_blank_nl_line {
            let (top, bottom) = self.empty_line(draft, line_start)?;
            let spaces = draft.text[line_start..draft.cursor].chars().count();
            let hang = if draft.on_hanging_row() {
                self.hang(draft).unwrap_or(0.0)
            } else {
                0.0
            };
            let start = match draft.margin_row() {
                Some(margin) if self.turn == Turn::Upright => margin,
                _ => self.left_edge() + hang,
            };
            let x = start + spaces as f64 * (bottom - top) * 0.28;
            return Some((x, top, bottom));
        }
        // Typed on a line below the last one the page shows yet: it starts there.
        if let (Some(last), Some(&(at, _))) = (
            self.letters.last(),
            draft.counted().get(self.letters.len() - 1),
        ) && at < draft.cursor
        {
            let breaks = draft.text[at..draft.cursor].matches('\n').count();
            if breaks > 0 {
                let dy = breaks as f64 * self.line_step(draft);
                return Some((self.left_edge(), last.rect[1] + dy, last.rect[3] + dy));
            }
        }
        let side = match self.side(draft)? {
            Side::Before(i) | Side::After(i) if i >= self.letters.len() => {
                Side::After(self.letters.len().checked_sub(1)?)
            }
            side => side,
        };
        let (letter, x) = match side {
            Side::Before(i) => {
                let l = self.letters.get(i)?;
                // Before the spaces that stand between the cursor and the letter (a row that
                // starts with spaces after a line break).
                let spaces = draft.counted().get(i).map_or(0, |&(at, _)| {
                    let between = draft.text.get(draft.cursor..at).unwrap_or("");
                    between.chars().filter(|c| c.is_whitespace()).count()
                });
                (l, l.rect[0] - spaces as f64 * space_after(l))
            }
            Side::After(i) => {
                let l = self.letters.get(i)?;
                // After the spaces and hyphens typed behind the letter: where the page has them,
                // and a quarter of a line on for each space it lacks.
                let typed = || {
                    let before = draft.text[..draft.cursor].chars().rev();
                    before
                        .take_while(|&c| !counts(c) && c != '\n')
                        .filter(|&c| c.is_whitespace() || c == '-')
                };
                let drawn = self
                    .tails
                    .iter()
                    .filter(|(of, _, _)| *of == i)
                    .take(typed().count());
                let x = drawn.clone().last().map_or(l.rect[2], |(_, r, _)| r[2]);
                let missing = typed().count() - drawn.count();
                let spaces = typed().take(missing).filter(|c| c.is_whitespace()).count();
                // At the end of a row that the page breaks with a hyphen the draft does not have
                // (a word split in two), the cursor stands after that hyphen.
                let ends_row = self.letters.get(i + 1).is_some_and(|n| n.line != l.line);
                let hyphen = (typed().next().is_none() && ends_row)
                    .then(|| self.tails.iter().find(|(of, _, h)| *of == i && *h))
                    .flatten();
                let x = hyphen.map_or(x, |(_, r, _)| r[2]);
                (l, x + spaces as f64 * space_after(l))
            }
        };
        Some((x, letter.rect[1], letter.rect[3]))
    }

    /// The draft offset nearest to the point (x, y) on the page, among letters of `lines`
    /// (all lines when `None`).
    fn offset_at(&self, draft: &Draft, x: f64, y: f64, line: Option<u32>) -> Option<usize> {
        self.offset_in_line(draft, x, y, line).map(|(at, _)| at)
    }

    /// As `offset_at`, and whether the offset is the start of the row it was found on (a place
    /// a split word's lower row starts at, which is the upper row's end as well).
    fn offset_in_line(
        &self,
        draft: &Draft,
        x: f64,
        y: f64,
        line: Option<u32>,
    ) -> Option<(usize, bool)> {
        let counted = draft.counted();
        let mid = |l: &Letter| (l.rect[1] + l.rect[3]) / 2.0;
        // The line: the one whose letters are nearest in height. A row split in two by a
        // picture is two lines at the same height: of those, the one nearest in x.
        let line = match line {
            Some(line) => line,
            None => {
                let dy = |l: &Letter| (mid(l) - y).abs();
                let nearest = self.letters.iter().map(dy).min_by(f64::total_cmp)?;
                let dx = |l: &Letter| (x - (l.rect[0] + l.rect[2]) / 2.0).abs();
                self.letters
                    .iter()
                    .filter(|l| dy(l) - nearest < (l.rect[3] - l.rect[1]) * 0.25)
                    .min_by(|a, b| dx(a).total_cmp(&dx(b)))?
                    .line
            }
        };
        let (index, letter) = self
            .letters
            .iter()
            .enumerate()
            .filter(|(_, l)| l.line == line)
            .min_by(|(_, a), (_, b)| {
                let da = (x - (a.rect[0] + a.rect[2]) / 2.0).abs();
                let db = (x - (b.rect[0] + b.rect[2]) / 2.0).abs();
                da.total_cmp(&db)
            })?;
        let (at, ch) = *counted.get(index)?;
        if x < (letter.rect[0] + letter.rect[2]) / 2.0 {
            let first = index == 0 || self.letters[index - 1].line != letter.line;
            Some((at, first))
        } else {
            Some((at + ch.len_utf8(), false))
        }
    }

    /// The draft offset nearest the point (x, y) on the page.
    pub fn offset_near(&self, draft: &Draft, x: f64, y: f64) -> Option<usize> {
        self.offset_near_row(draft, x, y).map(|(at, _)| at)
    }

    /// As `offset_near`, and whether the offset is the start of the row clicked (see
    /// `Draft::row_start`).
    pub fn offset_near_row(&self, draft: &Draft, x: f64, y: f64) -> Option<(usize, bool)> {
        let (x, y) = self.turn.point(x, y);
        let upright = self.upright();
        // An empty line nearer than the rows of letters.
        let away = |top: f64, bottom: f64| ((top + bottom) / 2.0 - y).abs();
        let letters = upright.letters.iter().map(|l| away(l.rect[1], l.rect[3]));
        let nearest = letters.fold(f64::INFINITY, f64::min);
        let starts = std::iter::once(0).chain(draft.text.match_indices('\n').map(|(i, _)| i + 1));
        let empty = starts
            .filter(|&at| draft.text.contains('\n') && draft.line_bounds(at) == (at, at))
            .filter_map(|at| {
                let (top, bottom) = upright.empty_line(draft, at)?;
                Some((at, away(top, bottom)))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match empty {
            Some((at, d)) if d < nearest => Some((at, false)),
            _ => upright.offset_in_line(draft, x, y, None),
        }
    }

    /// As `offset_near_row`, for a click anywhere beside the text: under its last row it is the
    /// end, also when empty lines follow, which have no letters on the page.
    pub fn offset_near_or_end_row(&self, draft: &Draft, x: f64, y: f64) -> Option<(usize, bool)> {
        let foot = self.letters.iter().map(|l| l.rect[3]);
        if draft.text.ends_with('\n') && y > foot.fold(f64::NEG_INFINITY, f64::max) {
            return Some((draft.text.len(), false));
        }
        self.offset_near_row(draft, x, y)
    }

    /// Boxes to highlight for the draft's bytes `range`: one per line of the page, from the
    /// first selected letter on it to the last.
    pub fn boxes(&self, draft: &Draft, range: Range<usize>) -> Vec<[f64; 4]> {
        if self.turn != Turn::Upright {
            let boxes = self.upright().boxes(draft, range);
            return boxes
                .into_iter()
                .map(|b| self.turn.rect(b, Turn::back))
                .collect();
        }
        let mut out: Vec<(u32, [f64; 4])> = Vec::new();
        for ((at, _), letter) in draft.counted().iter().zip(&self.letters) {
            if !range.contains(at) {
                continue;
            }
            match out.last_mut() {
                Some((line, b)) if *line == letter.line => {
                    *b = [
                        b[0].min(letter.rect[0]),
                        b[1].min(letter.rect[1]),
                        b[2].max(letter.rect[2]),
                        b[3].max(letter.rect[3]),
                    ];
                }
                _ => out.push((letter.line, letter.rect)),
            }
        }
        out.into_iter().map(|(_, b)| b).collect()
    }

    /// The line the cursor is on, and its x position.
    fn cursor_line(&self, draft: &Draft) -> Option<(u32, f64)> {
        let (x, _, _) = self.cursor(draft)?;
        let i = match self.side(draft)? {
            Side::Before(i) | Side::After(i) => i,
        };
        Some((self.letters.get(i)?.line, x))
    }

    /// The paragraph's lines in order, as the text layer numbers them.
    fn lines(&self) -> Vec<u32> {
        let mut lines: Vec<u32> = self.letters.iter().map(|l| l.line).collect();
        lines.dedup();
        lines
    }

    /// Moves the cursor one line up (`-1`) or down (`1`), keeping its x position (or the `goal`
    /// x of a run of Up and Down presses, when given). Past the first or last line it goes to
    /// the start or end of the paragraph and says it did not move by a line (`moved` false), so
    /// the caller can go on into the next paragraph instead. Handles blank `\n` lines cleanly.
    pub fn vertical(&self, draft: &mut Draft, step: i32, goal: Option<f64>) -> Vertical {
        if self.turn != Turn::Upright {
            return self.upright().vertical(draft, step, goal);
        }
        draft.pending = None;
        let (line_start, line_end) = draft.line_bounds(draft.cursor);
        let on_blank_nl_line = !draft.text[line_start..line_end].chars().any(counts)
            && (line_start > 0 || line_end < draft.text.len());
        let x =
            goal.unwrap_or_else(|| self.cursor(draft).map_or_else(|| self.left_edge(), |c| c.0));
        // The row the cursor stands on, before its place on a split word is forgotten.
        let here = self.cursor_line(draft);
        draft.row_start = None;
        let went = |moved: bool| Vertical { moved, x: Some(x) };
        if on_blank_nl_line {
            if step < 0 {
                if line_start == 0 {
                    draft.cursor = 0;
                    return went(false);
                }
                let prev_end = line_start - 1;
                let (prev_start, _) = draft.line_bounds(prev_end);
                if !draft.text[prev_start..prev_end].chars().any(counts) {
                    draft.cursor = prev_start;
                } else {
                    let counted = draft.counted();
                    let before = counted.partition_point(|&(at, _)| at < line_start);
                    if before > 0 {
                        let target_line =
                            self.letters[(before - 1).min(self.letters.len() - 1)].line;
                        if let Some(at) = self.offset_at(draft, x, 0.0, Some(target_line)) {
                            draft.cursor = at;
                        }
                    } else {
                        draft.cursor = 0;
                        return went(false);
                    }
                }
            } else if line_end >= draft.text.len() {
                draft.cursor = draft.text.len();
                return went(false);
            } else {
                let next_start = line_end + 1;
                let (_, next_end) = draft.line_bounds(next_start);
                if !draft.text[next_start..next_end].chars().any(counts) {
                    draft.cursor = next_start;
                } else {
                    let counted = draft.counted();
                    let after = counted.partition_point(|&(at, _)| at < next_start);
                    if let Some(l) = self.letters.get(after)
                        && let Some(at) = self.offset_at(draft, x, 0.0, Some(l.line))
                    {
                        draft.cursor = at;
                    } else {
                        draft.cursor = draft.text.len();
                        return went(false);
                    }
                }
            }
            return went(true);
        }
        // Check if stepping into an immediately adjacent empty '\n' line.
        if step < 0 && line_start > 0 {
            let prev_end = line_start - 1;
            let (prev_start, _) = draft.line_bounds(prev_end);
            // Only if we're on the first visual line of this '\n'-paragraph.
            let counted = draft.counted();
            let first_on_para = counted.partition_point(|&(at, _)| at < line_start);
            let on_first_visual = self
                .cursor_line(draft)
                .and_then(|(line, _)| self.letters.get(first_on_para).map(|l| l.line == line))
                .unwrap_or(false);
            if on_first_visual && !draft.text[prev_start..prev_end].chars().any(counts) {
                draft.cursor = prev_start;
                return went(true);
            }
        }
        if step > 0 && line_end < draft.text.len() {
            let next_start = line_end + 1;
            let (_, next_end) = draft.line_bounds(next_start);
            let counted = draft.counted();
            let last_on_para = counted.partition_point(|&(at, _)| at < line_end);
            let on_last_visual = last_on_para > 0
                && self
                    .cursor_line(draft)
                    .and_then(|(line, _)| {
                        self.letters
                            .get((last_on_para - 1).min(self.letters.len().saturating_sub(1)))
                            .map(|l| l.line == line)
                    })
                    .unwrap_or(false);
            if on_last_visual && !draft.text[next_start..next_end].chars().any(counts) {
                draft.cursor = next_start;
                return went(true);
            }
        }
        let Some((line, _)) = here else {
            return went(false);
        };
        let lines = self.lines();
        let Some(here) = lines.iter().position(|&l| l == line) else {
            return went(false);
        };
        let target = here as i64 + i64::from(step);
        match usize::try_from(target).ok().and_then(|t| lines.get(t)) {
            Some(&line) => {
                if let Some((at, low)) = self.offset_in_line(draft, x, 0.0, Some(line)) {
                    draft.cursor = at;
                    draft.row_start = low.then_some(at);
                }
                went(true)
            }
            None if step < 0 => {
                draft.cursor = 0;
                went(false)
            }
            None => {
                draft.cursor = draft.text.len();
                went(false)
            }
        }
    }

    /// Moves the cursor to the start (`false`) or end (`true`) of its line on the page.
    pub fn line_edge(&self, draft: &mut Draft, end: bool) {
        if self.turn != Turn::Upright {
            return self.upright().line_edge(draft, end);
        }
        draft.pending = None;
        let (line_start, line_end) = draft.line_bounds(draft.cursor);
        let on_blank_nl_line = !draft.text[line_start..line_end].chars().any(counts)
            && (line_start > 0 || line_end < draft.text.len());
        if on_blank_nl_line {
            draft.cursor = if end { line_end } else { line_start };
            draft.row_start = None;
            return;
        }
        let Some((line, _)) = self.cursor_line(draft) else {
            draft.row_start = None;
            return;
        };
        draft.row_start = None;
        let counted = draft.counted();
        let on_line = self
            .letters
            .iter()
            .enumerate()
            .filter(|(_, l)| l.line == line)
            .map(|(i, _)| i);
        let index = if end { on_line.max() } else { on_line.min() };
        if let Some((at, ch)) = index.and_then(|i| counted.get(i).copied()) {
            draft.cursor = if end { at + ch.len_utf8() } else { at };
            draft.row_start = (!end).then_some(at);
        }
    }

    /// How the page would look with `draft` in place of `shown`, the draft whose letters these
    /// are, worked out from the picture on screen until the engine draws `draft` itself: the
    /// rest of the changed row moves by the width of the letters typed or removed, the typed
    /// letters are copied from the same letters elsewhere in the paragraph (or else drawn with
    /// a system font, `measure` giving their width in points).
    ///
    /// `None` when there is nothing to preview or it cannot be shown soundly: nothing changed,
    /// turned text, a selection, a change of formatting, a change across rows, typed letters of mixed looks,
    /// or a place the letters do not tell. Rewrapping and justification are left to the engine.
    pub fn preview(
        &self,
        shown: &Draft,
        draft: &Draft,
        measure: &dyn Fn(char, &Format) -> f64,
    ) -> Option<Preview> {
        if draft.selection().is_some() || self.turn != Turn::Upright {
            return None;
        }
        let old: Vec<(usize, char)> = shown.text.char_indices().collect();
        let new: Vec<(usize, char)> = draft.text.char_indices().collect();
        if shown.formats.len() != old.len() || draft.formats.len() != new.len() {
            return None;
        }
        let same =
            |i: usize, j: usize| old[i].1 == new[j].1 && shown.formats[i] == draft.formats[j];
        let mut p = 0;
        while p < old.len() && p < new.len() && same(p, p) {
            p += 1;
        }
        // A letter typed before the same letter (a space before a space) could be either of the
        // two: it is the one the cursor stands behind.
        let typed = new.len().saturating_sub(old.len());
        let behind = draft.index(draft.cursor);
        if typed > 0
            && behind >= typed
            && behind - typed < p
            && (behind - typed..old.len()).all(|i| same(i, i + typed))
        {
            p = behind - typed;
        }
        let mut s = 0;
        while s < old.len() - p && s < new.len() - p && same(old.len() - 1 - s, new.len() - 1 - s) {
            s += 1;
        }
        let (removed, inserted) = (p..old.len() - s, p..new.len() - s);
        let removed_text: String = old[removed.clone()].iter().map(|&(_, c)| c).collect();
        let inserted_text: String = new[inserted.clone()].iter().map(|&(_, c)| c).collect();
        // Nothing changed, or the same letters with another look (a change of formatting),
        // or a hard line break was added/removed (the engine lays out the new lines).
        // (A line break is no letter: the engine moves the rest of the row to a new row, which
        // is not worked out here, and the picture stays as it is until that is drawn.)
        let is_break = |c: char| c == '\n' || LINE_BREAK.contains(c);
        if removed_text == inserted_text
            || removed_text.contains(is_break)
            || inserted_text.contains(is_break)
        {
            return None;
        }
        let look = match draft.formats.get(inserted.clone()) {
            Some([first, rest @ ..]) if rest.iter().all(|f| f == first) => Some(first.clone()),
            Some([]) => None,
            _ => return None,
        };

        // The paragraph's letters by character number of `shown`.
        let counted: Vec<Option<usize>> = {
            let mut n = 0;
            old.iter()
                .map(|&(_, c)| {
                    counts(c).then(|| {
                        n += 1;
                        n - 1
                    })
                })
                .collect()
        };
        if counted.iter().flatten().count() != self.letters.len() {
            return None;
        }
        let letter = |i: usize| counted.get(i).copied().flatten().map(|n| &self.letters[n]);
        let before = p.checked_sub(1).and_then(letter);
        let after = letter(removed.end);
        let first_removed = (!removed.is_empty())
            .then(|| letter(removed.start))
            .flatten();
        let last_removed = (!removed.is_empty())
            .then(|| letter(removed.end - 1))
            .flatten();
        // Typed behind a space or hyphen with no letter right after it (at a row's end, or with
        // another space there): the cursor's place, and the letter before.
        let in_gap = (removed.is_empty() && after.is_none())
            .then(|| {
                let tail = old[..p].iter().rev();
                let tail = tail.take_while(|&&(_, c)| !counts(c) && c != '\n').count();
                let l = (p - tail).checked_sub(1).and_then(letter)?;
                let mut at = shown.clone();
                at.anchor = None;
                at.cursor = old.get(p).map_or(shown.text.len(), |&(at, _)| at);
                Some((self.cursor(&at)?.0, l))
            })
            .flatten();

        // Typed on an empty line: a row of its own, with no letter on it.
        let tail = old[..p].iter().rev().take_while(|&&(_, c)| !counts(c));
        let empty_line = (removed.is_empty()
            && after.is_none()
            && old.get(p).is_none_or(|&(_, c)| c == '\n')
            && tail.clone().any(|&(_, c)| c == '\n'))
        .then(|| {
            let mut at = shown.clone();
            at.anchor = None;
            at.cursor = old.get(p).map_or(shown.text.len(), |&(at, _)| at);
            let (x, top, bottom) = self.cursor(&at)?;
            Some(Letter {
                ch: ' ',
                rect: [x, top, x, bottom],
                line: u32::MAX,
            })
        })
        .flatten();

        // Where the change starts, and the letter that tells the row.
        let (start, anchor) = match (first_removed, before, after) {
            (Some(l), _, _) => (l.rect[0], l),
            (None, Some(l), _) => (l.rect[2], l),
            // Typed after a space: just before the next letter.
            (None, None, Some(l)) if removed.is_empty() => (l.rect[0], l),
            (None, None, None) => match &empty_line {
                Some(l) => (l.rect[0], l),
                None => in_gap?,
            },
            _ => return None,
        };
        let line = anchor.line;
        // Where the rest of the row starts in the picture shown.
        let rest = if removed.is_empty() {
            start
        } else if let Some(l) = last_removed {
            l.rect[2]
        } else {
            after.filter(|l| l.line == line)?.rect[0]
        };
        let removed_on_row = removed.clone().filter_map(letter).all(|l| l.line == line);
        if !removed_on_row || rest < start - 0.01 {
            return None;
        }

        // The rest of the row: the letters after the change, up to the row's end.
        let first_after = counted[removed.end..].iter().flatten().next().copied();
        let row_end = first_after
            .map(|n| {
                self.letters[n..]
                    .iter()
                    .take_while(|l| l.line == line)
                    .map(|l| l.rect[2])
                    .fold(rest, f64::max)
            })
            .unwrap_or(rest);
        let on_row = || self.letters.iter().filter(|l| l.line == line);
        let top = on_row().map(|l| l.rect[1]).fold(anchor.rect[1], f64::min);
        let bottom = on_row().map(|l| l.rect[3]).fold(anchor.rect[3], f64::max);
        // A single row does not tell how wide the paragraph may get.
        let limit = if self.letters.iter().all(|l| l.line == line) {
            f64::INFINITY
        } else {
            let rights = self.letters.iter().map(|l| l.rect[2]);
            rights.fold(row_end, f64::max)
        };

        // The typed letters, one after the other from `start`.
        let space = self.space_width(&old, &counted);
        let mut glyphs = Vec::new();
        let mut widths = Vec::new();
        let mut x = start;
        for (n, &(_, ch)) in new[inserted.clone()].iter().enumerate() {
            let format = look.clone().unwrap_or_default();
            // The same letter in the same look, on the same row if it has one (the same
            // background is likelier there).
            let same = |i: usize| {
                (old[i].1 == ch && shown.formats[i] == format)
                    .then(|| letter(i))
                    .flatten()
            };
            let found = (!ch.is_whitespace())
                .then(|| {
                    let mut all = (0..old.len()).filter_map(same);
                    let first = all.next()?;
                    Some(
                        std::iter::once(first)
                            .chain(all)
                            .find(|l| l.line == line)
                            .unwrap_or(first),
                    )
                })
                .flatten();
            let width = match found {
                Some(l) => {
                    glyphs.push(PreviewGlyph::Copy {
                        from: l.rect,
                        x,
                        ch,
                        format,
                    });
                    l.rect[2] - l.rect[0]
                }
                None if ch.is_whitespace() => space.unwrap_or_else(|| measure(' ', &format)),
                None => {
                    let w = measure(ch, &format);
                    glyphs.push(PreviewGlyph::Draw { ch, format, x });
                    w
                }
            };
            widths.push((new[inserted.start + n].0, width));
            x += width;
        }
        let shift = (x - start) - (rest - start);
        let gap = self.gap_near(&old, &counted, line, start);

        // A justified row keeps its right edge: the engine gives the width taken or freed to
        // the spaces between the row's words, so the words move instead of the row's end.
        // (A tab goes to its stop and is left to the engine.)
        let changes_tabs = removed_text
            .chars()
            .chain(inserted_text.chars())
            .any(|c| c.is_whitespace() && c != ' ');
        let typed_spaces = inserted_text.chars().filter(|&c| c == ' ').count();
        let ink = (anchor.rect[3] - anchor.rect[1]) * 0.15;
        let spread = (!changes_tabs && gap.is_some())
            .then(|| {
                let change = [start, rest];
                self.justified_spread(
                    &old,
                    &counted,
                    line,
                    change,
                    shift,
                    typed_spaces,
                    ink,
                    space,
                )
            })
            .flatten();
        let lead = spread.as_ref().map_or(0.0, |s| s.lead);
        let widen = spread.as_ref().map_or(0.0, |s| s.widen);
        for glyph in &mut glyphs {
            match glyph {
                PreviewGlyph::Copy { x, .. } | PreviewGlyph::Draw { x, .. } => {
                    // Behind each typed space that is stretched with the others.
                    let mut end = start;
                    let mut wider = 0.0;
                    for (&(_, w), &(_, c)) in widths.iter().zip(&new[inserted.clone()]) {
                        if end >= *x - 1e-6 {
                            break;
                        }
                        end += w;
                        if c == ' ' {
                            wider += widen;
                        }
                    }
                    *x += lead + wider;
                }
            }
        }
        for ((_, w), &(_, c)) in widths.iter_mut().zip(&new[inserted.clone()]) {
            if c == ' ' {
                *w += widen;
            }
        }

        // The cursor in `draft`.
        let new_start = new.get(p).map_or(draft.text.len(), |&(at, _)| at);
        let new_end = new
            .get(inserted.end)
            .map_or(draft.text.len(), |&(at, _)| at);
        let old_end = old.get(removed.end).map_or(shown.text.len(), |&(at, _)| at);
        let cursor = if (new_start..=new_end).contains(&draft.cursor) {
            let typed: f64 = widths
                .iter()
                .filter(|&&(at, _)| at < draft.cursor)
                .map(|&(_, w)| w)
                .sum();
            Some((start + lead + typed, anchor.rect[1], anchor.rect[3]))
        } else {
            let mut at = shown.clone();
            at.anchor = None;
            at.cursor = if draft.cursor < new_start {
                draft.cursor
            } else {
                draft.cursor - new_end + old_end
            };
            self.cursor(&at).map(|(cx, ct, cb)| {
                let on_row = (ct - anchor.rect[1]).abs() < 0.5;
                let x = match &spread {
                    Some(s) if on_row => s.moved(cx),
                    _ if on_row && draft.cursor > new_end && cx >= rest - 0.01 => cx + shift,
                    _ => cx,
                };
                (x, ct, cb)
            })
        };

        Some(Preview {
            top,
            bottom,
            em: [anchor.rect[1], anchor.rect[3]],
            start,
            rest,
            row_end,
            shift,
            limit,
            gap,
            glyphs,
            cursor,
            spread,
        })
    }

    /// How the words of row `line` move when the change from `change[0]` to `change[1]` in
    /// the picture makes it `shift` wider, if the row is justified: the row keeps both edges
    /// and each space between its words gets `-shift / spaces` wider. A removed space is not
    /// one of them; the `typed_spaces` (each `space` wide in `shift`) are, and end as wide as
    /// the others. `ink` is how far a letter's ink can reach past its box; `space` the
    /// paragraph's narrowest space.
    ///
    /// The row counts as justified when it is not the paragraph's last, reaches the
    /// paragraph's right edge, and either another row ends there too or its spaces are wider
    /// than the paragraph's narrowest. `None` otherwise, or when the spaces would get too
    /// narrow (the engine then moves a word to the next row instead).
    #[allow(clippy::too_many_arguments)]
    fn justified_spread(
        &self,
        old: &[(usize, char)],
        counted: &[Option<usize>],
        line: u32,
        change: [f64; 2],
        shift: f64,
        typed_spaces: usize,
        ink: f64,
        space: Option<f64>,
    ) -> Option<Spread> {
        let row: Vec<usize> = counted
            .iter()
            .flatten()
            .copied()
            .filter(|&n| self.letters[n].line == line)
            .collect();
        let (&first, &last) = (row.first()?, row.last()?);
        if !self.letters[last + 1..].iter().any(|l| l.line != line) {
            return None;
        }
        let right = |l: u32| {
            self.letters
                .iter()
                .filter(|x| x.line == l)
                .map(|x| x.rect[2])
                .fold(f64::MIN, f64::max)
        };
        let edge = self
            .letters
            .iter()
            .map(|l| l.rect[2])
            .fold(f64::MIN, f64::max);
        if edge - right(line) > 0.5 {
            return None;
        }
        // A space typed at either end of the row stretches nothing.
        if typed_spaces > 0
            && (change[0] >= self.letters[last].rect[2] - 0.01
                || change[0] <= self.letters[first].rect[0] + 0.01)
        {
            return None;
        }

        // The spaces between the row's words: the two letters on either side.
        let mut spaces: Vec<(usize, usize)> = Vec::new();
        let mut prev: Option<(usize, bool)> = None;
        for (i, &(_, c)) in old.iter().enumerate() {
            match counted[i] {
                Some(n) => {
                    if let Some((m, true)) = prev
                        && self.letters[m].line == line
                        && self.letters[n].line == line
                    {
                        spaces.push((m, n));
                    }
                    prev = Some((n, false));
                }
                None => {
                    if let Some((m, spaced)) = prev {
                        prev = Some((m, spaced || c.is_whitespace()));
                    }
                }
            }
        }
        // A space that was removed takes up nothing.
        spaces.retain(|&(m, n)| {
            let (left, right) = (self.letters[m].rect[2], self.letters[n].rect[0]);
            change[1] - change[0] < 0.01 || left < change[0] - 0.01 || right > change[1] + 0.01
        });
        if spaces.is_empty() {
            return None;
        }
        let width = |&(m, n): &(usize, usize)| self.letters[n].rect[0] - self.letters[m].rect[2];
        let narrowest = spaces.iter().map(width).fold(f64::MAX, f64::min);
        let space = space.unwrap_or(narrowest);
        let mut lines: Vec<u32> = self.letters.iter().map(|l| l.line).collect();
        lines.dedup();
        let at_edge = lines
            .iter()
            .filter(|&&l| l != line && edge - right(l) <= 0.5)
            .count();
        if at_edge == 0 && narrowest <= space + 0.3 {
            return None;
        }
        // Typed spaces come out as wide as the row's others: `mean + step`.
        let typed = typed_spaces as f64;
        let mean = spaces.iter().map(width).sum::<f64>() / spaces.len() as f64;
        let step = -(shift + typed * (mean - space)) / (spaces.len() as f64 + typed);
        let widen = if typed_spaces > 0 {
            mean + step - space
        } else {
            0.0
        };
        let shift = shift + typed * widen;
        if narrowest + step < space * 0.5 {
            return None;
        }

        // The row cut at the middle of each space; the change splits its own word.
        let mut cuts = vec![self.letters[first].rect[0] - ink];
        cuts.extend(
            spaces
                .iter()
                .map(|&(m, n)| (self.letters[m].rect[2] + self.letters[n].rect[0]) / 2.0),
        );
        cuts.push(right(line) + ink);
        let word = cuts[1..cuts.len() - 1]
            .iter()
            .filter(|&&c| c < change[0])
            .count();
        let mut pieces = Vec::new();
        for (j, w) in cuts.windows(2).enumerate() {
            let dx = j as f64 * step;
            if j < word {
                pieces.push(([w[0], w[1]], dx));
            } else if j == word {
                pieces.push(([w[0], change[0]], dx));
                pieces.push(([change[1], w[1]], dx + shift));
            } else {
                pieces.push(([w[0], w[1]], dx + shift));
            }
        }
        let moving = pieces
            .iter()
            .filter(|(_, dx)| dx.abs() > 1e-6)
            .map(|(r, _)| r[0])
            .fold(change[0], f64::min);
        Some(Spread {
            fill: [moving, cuts[cuts.len() - 1]],
            pieces,
            lead: word as f64 * step,
            widen,
        })
    }

    /// The middle of the space between two words of row `line` nearest to x (only background
    /// shows there), as its left and right edge.
    fn gap_near(
        &self,
        old: &[(usize, char)],
        counted: &[Option<usize>],
        line: u32,
        x: f64,
    ) -> Option<[f64; 2]> {
        let mut prev: Option<(usize, bool)> = None;
        let mut best: Option<(f64, [f64; 2])> = None;
        for (i, &(_, c)) in old.iter().enumerate() {
            match counted[i] {
                Some(n) => {
                    if let Some((m, true)) = prev {
                        let (a, b) = (&self.letters[m], &self.letters[n]);
                        let width = b.rect[0] - a.rect[2];
                        if a.line == line && b.line == line && width > 0.5 {
                            let edges = [a.rect[2] + width * 0.25, b.rect[0] - width * 0.25];
                            let distance = ((edges[0] + edges[1]) / 2.0 - x).abs();
                            if best.is_none_or(|(d, _)| distance < d) {
                                best = Some((distance, edges));
                            }
                        }
                    }
                    prev = Some((n, false));
                }
                None => {
                    if let Some((m, spaced)) = prev {
                        prev = Some((m, spaced || c.is_whitespace()));
                    }
                }
            }
        }
        best.map(|(_, edges)| edges)
    }

    /// The width of a space in the paragraph: the narrowest gap between two letters of one row
    /// with a space between them. `None` when no row has one.
    fn space_width(&self, old: &[(usize, char)], counted: &[Option<usize>]) -> Option<f64> {
        let mut prev: Option<(usize, bool)> = None;
        let mut best: Option<f64> = None;
        for (i, &(_, c)) in old.iter().enumerate() {
            match counted[i] {
                Some(n) => {
                    if let Some((m, true)) = prev {
                        let (a, b) = (&self.letters[m], &self.letters[n]);
                        let gap = b.rect[0] - a.rect[2];
                        if a.line == b.line && gap > 0.0 {
                            best = Some(best.map_or(gap, |g: f64| g.min(gap)));
                        }
                    }
                    prev = Some((n, false));
                }
                None => {
                    if let Some((m, spaced)) = prev {
                        prev = Some((m, spaced || c.is_whitespace()));
                    }
                }
            }
        }
        best
    }
}

/// What a change of the draft looks like before the engine draws it (see
/// [`Placement::preview`]). All in page points, y down.
#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    /// Top and bottom of the changed row: its letters' boxes.
    pub top: f64,
    pub bottom: f64,
    /// Top and bottom of the box of a letter of the row at the change (where typed letters go).
    pub em: [f64; 2],
    /// Where the change starts on the row.
    pub start: f64,
    /// Where the rest of the row starts in the picture on screen, and where it ends.
    pub rest: f64,
    pub row_end: f64,
    /// How far the rest of the row moves (to the right when positive).
    pub shift: f64,
    /// The right edge of the paragraph's widest row: the moved rest goes no further (as far as
    /// it likes when there is one row only).
    pub limit: f64,
    /// The middle of the space between two words of the row nearest to the change: background
    /// to put under typed letters drawn with a system font.
    pub gap: Option<[f64; 2]>,
    /// The typed letters (spaces draw nothing).
    pub glyphs: Vec<PreviewGlyph>,
    /// The cursor: x, top and bottom.
    pub cursor: Option<(f64, f64, f64)>,
    /// For a justified row, how its words move (in place of `shift`, which then only tells
    /// the change's own width). The glyphs' x already include it.
    pub spread: Option<Spread>,
}

impl Preview {
    /// Where the box of an unchanged word in the picture goes.
    pub fn moved(&self, [x0, y0, x1, y1]: [f64; 4]) -> [f64; 4] {
        let on_row = y0 >= self.top - 0.5 && y1 <= self.bottom + 0.5;
        if !on_row {
            return [x0, y0, x1, y1];
        }
        if let Some(spread) = &self.spread {
            return [spread.moved(x0), y0, spread.moved(x1), y1];
        }
        if x0 < self.rest - 0.01 || x0 > self.row_end {
            return [x0, y0, x1, y1];
        }
        // What is moved past the paragraph's right edge is cut off there.
        let edge = self.limit.max(self.row_end);
        [
            (x0 + self.shift).min(edge),
            y0,
            (x1 + self.shift).min(edge),
            y1,
        ]
    }
}

/// How the words of a justified row move in a [`Preview`]: the row keeps its edges and the
/// spaces between words take up the change.
#[derive(Clone, Debug, PartialEq)]
pub struct Spread {
    /// From where to where the row is covered with background before the pieces go on it.
    pub fill: [f64; 2],
    /// Parts of the row in the picture (left and right edge) and how far each moves.
    pub pieces: Vec<([f64; 2], f64)>,
    /// How far the start of the change moves.
    pub lead: f64,
    /// How much wider each typed space is than the paragraph's narrowest.
    pub widen: f64,
}

impl Spread {
    /// Where x of the picture goes.
    pub fn moved(&self, x: f64) -> f64 {
        self.pieces
            .iter()
            .find(|(r, _)| r[0] - 1e-6 <= x && x <= r[1] + 1e-6)
            .map_or(x, |(_, dx)| x + dx)
    }
}

/// A typed letter in a [`Preview`].
#[derive(Clone, Debug, PartialEq)]
pub enum PreviewGlyph {
    /// The same letter, in the same look, as the picture on screen shows it elsewhere in the
    /// paragraph: its box there, and the x it goes to (and the letter, should it be drawn after
    /// all).
    Copy {
        from: [f64; 4],
        x: f64,
        ch: char,
        format: Format,
    },
    /// A letter the paragraph does not show: drawn with a system font at x.
    Draw { ch: char, format: Format, x: f64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caret_kept_from_before_lands_on_a_letter() {
        let text = "creative destruction.” ışığa";
        for at in 0..text.len() + 4 {
            let start = letter_start(text, at);
            assert!(text.is_char_boundary(start) && start <= at.min(text.len()));
        }
        // Inside ” (bytes 21..24) and inside ı.
        assert_eq!(letter_start(text, 23), 21);
        let mut draft = Draft::new(text.to_owned(), Vec::new());
        draft.put_caret(23, Some(26));
        assert_eq!((draft.cursor, draft.anchor), (21, Some(25)));
        // What goes by lines works there: the list button on the paragraph.
        draft.toggle_list(false);
        assert!(draft.text.starts_with("• "));
    }

    /// Letters 10 points wide, 12 high, one line per word list, starting at x = 0.
    fn page(lines: &[&str]) -> Vec<Letter> {
        let mut out = Vec::new();
        for (n, text) in lines.iter().enumerate() {
            let top = n as f64 * 20.0;
            for (i, ch) in text.chars().enumerate() {
                let left = i as f64 * 10.0;
                out.push(Letter {
                    ch,
                    rect: [left, top, left + 10.0, top + 12.0],
                    line: n as u32,
                });
            }
        }
        out
    }

    fn draft(text: &str, cursor: usize) -> Draft {
        let mut d = Draft::new(text.into(), Vec::new());
        d.cursor = cursor;
        d
    }

    #[test]
    fn the_caret_on_a_hanging_empty_row_is_known() {
        let mut d = draft("One\n", 4);
        assert!(!d.on_hanging_row());
        d.page_hang = true;
        assert!(d.on_hanging_row());
        d.blank_hang = Some(false);
        assert!(!d.on_hanging_row());
        d.blank_hang = Some(true);
        d.page_hang = false;
        assert!(d.on_hanging_row());
        d.cursor = 2;
        assert!(!d.on_hanging_row());
        let mut e = draft("One", 3);
        e.page_hang = true;
        assert!(!e.on_hanging_row());
    }

    /// A joined paragraph's letters look like the upper paragraph: its font, size, colour; the
    /// weight and slant of the lower one's mostly-bold or mostly-italic letters map onto the
    /// upper's, and a word that differs from them differs the same way.
    #[test]
    fn joined_letters_keep_their_own_look() {
        let body = Format {
            size: 12.0,
            ..Format::default()
        };
        let head = Format {
            bold: true,
            size: 20.0,
            color: [1.0, 0.0, 0.0],
            ..Format::default()
        };
        let italic = Format {
            italic: true,
            ..body.clone()
        };
        // Body text joined onto a heading, as in Google Docs: the heading stays bold, large and
        // red, the body text stays plain and small, and its italic word stays italic.
        let upper = Draft::new("Head".into(), vec![head.clone(); 4]);
        let mut formats = vec![body.clone(); 8];
        formats.extend(vec![italic.clone(); 3]);
        let lower = Draft::new("some body one".into(), formats);
        let joined = upper.joined(4, &lower, 0);
        assert_eq!(joined.text, "Headsome body one");
        assert_eq!(joined.formats[..4], vec![head.clone(); 4][..]);
        assert_eq!(joined.formats[4..], lower.formats[..]);
        // The heading's letters were the ones the engine would draw them like: their change to
        // plain text is sent.
        assert!(joined.ranges().iter().any(|r| r.bold == Some(false)));
        // A heading joined onto body text keeps its look too.
        let upper = Draft::new("Body ".into(), vec![body.clone(); 5]);
        let lower = Draft::new("Head".into(), vec![head.clone(); 4]);
        let joined = upper.joined(5, &lower, 0);
        assert!(joined.formats[5..].iter().all(|f| *f == head));
        assert!(joined.formats[..5].iter().all(|f| *f == body));
        // Two paragraphs of one look join as before.
        let lower = Draft::new("more".into(), vec![body.clone(); 4]);
        let joined = upper.joined(5, &lower, 0);
        assert_eq!(joined.formats, vec![body; 9]);
    }

    #[test]
    fn the_dominant_look_is_the_one_most_letters_have() {
        let bold = Format {
            bold: true,
            ..Format::default()
        };
        let mut formats = vec![bold.clone(); 2];
        formats.extend(vec![Format::default(); 7]);
        let d = Draft::new("Ab cdefghi".into(), formats);
        assert_eq!(d.dominant_format(), Some(Format::default()));
        assert_eq!(Draft::new("  ".into(), vec![bold]).dominant_format(), None);
    }

    #[test]
    fn typing_and_deleting_handle_multibyte_letters() {
        let mut d = draft("ab", 1);
        d.insert("ğ");
        assert_eq!(d, draft("ağb", 3));
        assert!(d.backspace());
        assert_eq!(d, draft("ab", 1));
        d.left();
        assert!(!d.backspace());
        assert!(d.delete());
        assert_eq!(d, draft("b", 0));
        d.right();
        assert!(!d.delete());
        assert_eq!(d.cursor, 1);
    }

    #[test]
    fn finds_a_rewrapped_paragraph_ignoring_spaces_and_hyphens() {
        let letters = page(&["xx One two", "three-", "four"]);
        let d = draft("One two threefour", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(p.letters.len(), 15);
        assert_eq!(p.letters[0].rect[0], 30.0);
    }

    #[test]
    fn finds_a_line_the_text_layer_filed_elsewhere() {
        // The heading grew a second line ("ddd") that lies over the body text, and the text
        // layer lists it after the body.
        let letters = page(&["Head one", "Body text", "ddd", "Next"]);
        let d = draft("Head one ddd", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(p.letters.len(), 10);
        assert_eq!(p.letters[7].rect[1], 40.0);
        assert_eq!(
            p.cursor(&draft("Head one ddd", 12)),
            Some((30.0, 40.0, 52.0))
        );
    }

    #[test]
    fn finds_a_paragraph_with_double_spaces_and_a_bold_letter_listed_apart() {
        // The layer lists the bold "e" of "bed" on a line of its own, after the row; the draft
        // has a double space and the row's closing space.
        let letters = page(&["Every morning,  Pam makes", "b", "d carefully", "e"]);
        let d = draft("Every morning,  Pam makes \nbed carefully", 0);
        assert!(
            Placement::find(&letters, &d, 0.0).is_none(),
            "the order is wrong"
        );
        let letters = page(&["Every morning,  Pam makes", "b", "e", "d carefully"]);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(p.letters.len(), 33);
        assert_eq!(p.letters[0].rect[0], 0.0);
    }

    #[test]
    fn a_stray_letter_does_not_count_as_found() {
        // "x" is on the page, but only on its own, far away: no piece of two or more.
        assert!(Placement::find(&page(&["abcdef", "zz x"]), &draft("abcxdef", 0), 0.0).is_none());
    }

    #[test]
    fn a_paragraph_is_looked_for_between_its_own_edges_first() {
        // Three table cells side by side whose rows begin alike: the text layer files each row
        // of the three as one line, so a copy of the middle cell's text runs from one cell on
        // into the next.
        let letters = page(&["ab ab ab", "cd ce cf"]);
        let p =
            Placement::find_across(&letters, &draft("ab ce", 0), Some((30.0, 50.0)), 0.0).unwrap();
        let xs: Vec<f64> = p.letters.iter().map(|l| l.rect[0]).collect();
        assert_eq!(xs, [30.0, 40.0, 30.0, 40.0]);
        // Not found there: the whole page is looked at, as before.
        let p =
            Placement::find_across(&letters, &draft("ab cf", 0), Some((0.0, 20.0)), 0.0).unwrap();
        assert_eq!(p.letters[3].rect[0], 70.0);
    }

    #[test]
    fn picks_the_copy_nearest_the_paragraph() {
        let letters = page(&["ab", "cd", "ab"]);
        let p = Placement::find(&letters, &draft("ab", 0), 39.0).unwrap();
        assert_eq!(p.top(), 40.0);
    }

    #[test]
    fn a_click_near_the_paragraph_is_on_it() {
        let p = Placement::find(&page(&["xx", "ab", "cd"]), &draft("ab cd", 0), 20.0).unwrap();
        assert!(p.contains(15.0, 30.0));
        assert!(p.contains(24.0, 15.0));
        assert!(!p.contains(15.0, 5.0));
        assert!(!p.contains(30.0, 30.0));
    }

    #[test]
    fn a_draft_not_on_the_page_is_not_found() {
        assert!(Placement::find(&page(&["abc"]), &draft("abd", 0), 0.0).is_none());
    }

    /// `page` turned a quarter left, as a sideways table is: rows run up the page, the next row
    /// is to the right.
    fn turned_up(lines: &[&str]) -> Vec<Letter> {
        let mut letters = page(lines);
        for l in &mut letters {
            let [x0, y0, x1, y1] = l.rect;
            l.rect = [y0, 500.0 - x1, y1, 500.0 - x0];
        }
        letters
    }

    #[test]
    fn in_text_turned_on_its_side_the_cursor_lies_and_a_click_finds_its_letter() {
        let letters = turned_up(&["abc", "def"]);
        let d = draft("abc def", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(p.turn, Turn::Up);
        // Before "a": a lying line at the bottom end of the first row, as wide as the row is high.
        assert_eq!(p.caret(&d), Some([0.0, 500.0, 12.0, 500.0]));
        assert_eq!(
            p.caret(&draft("abc def", 2)),
            Some([0.0, 480.0, 12.0, 480.0])
        );
        // A click on the upper half of "e" (second row, 20 to the right) is after "e".
        assert_eq!(p.offset_near(&d, 26.0, 482.0), Some(6));
        assert_eq!(p.offset_near(&d, 26.0, 488.0), Some(5));
        // The highlight of "bc" is one box up the first row.
        assert_eq!(p.boxes(&d, 1..3), vec![[0.0, 470.0, 12.0, 490.0]]);
        // End goes to the row's top end, Down to the row on the right.
        let mut at = draft("abc def", 1);
        p.line_edge(&mut at, true);
        assert_eq!(at.cursor, 3);
        let mut at = draft("abc def", 1);
        p.vertical(&mut at, 1, None);
        assert_eq!(at.cursor, 5);
    }

    #[test]
    fn upright_text_is_not_turned() {
        let d = draft("abc def", 0);
        let p = Placement::find(&page(&["abc", "def"]), &d, 0.0).unwrap();
        assert_eq!(p.turn, Turn::Upright);
        assert_eq!(p.caret(&d), Some([0.0, 0.0, 0.0, 12.0]));
    }

    #[test]
    fn the_cursor_at_a_row_end_stands_after_the_hyphen_that_breaks_the_word() {
        // "al-" on one row and "te" on the next: the draft has the word whole.
        let letters = page(&["al-", "te"]);
        let d = draft("alte", 2);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(p.cursor(&d), Some((30.0, 0.0, 12.0)));
        // Inside the row nothing changes.
        assert_eq!(p.cursor(&draft("alte", 1)), Some((10.0, 0.0, 12.0)));
    }

    #[test]
    fn the_cursor_after_a_line_break_is_on_the_new_row_also_before_a_space() {
        // Shift+Enter between "ab" and " cd": the new row starts with the space.
        let letters = page(&["ab", " cd"]);
        let d = draft("ab\n cd", 3);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        // One space (a quarter of the letter's height) before "c", on the lower row.
        assert_eq!(p.cursor(&d), Some((7.0, 20.0, 32.0)));
        // After that space it stands at "c".
        assert_eq!(p.cursor(&draft("ab\n cd", 4)), Some((10.0, 20.0, 32.0)));
        // Before the break it stays at the end of the upper row.
        assert_eq!(p.cursor(&draft("ab\n cd", 2)), Some((20.0, 0.0, 12.0)));
    }

    #[test]
    fn the_cursor_at_a_split_words_lower_row_start_is_drawn_there() {
        let letters = page(&["al-", "te"]);
        let mut d = draft("alte", 3);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        let upper = p.cursor(&draft("alte", 2)).unwrap();
        // Home on the lower row: typing goes before "t", and the cursor is drawn there.
        p.line_edge(&mut d, false);
        assert_eq!(d.cursor, 2);
        let lower = p.cursor(&d).unwrap();
        assert_eq!(lower.0, 0.0);
        assert!(lower.1 > upper.1, "{lower:?} below {upper:?}");
        // End on the lower row goes to its own end, not to the end of the row above.
        let mut end = d.clone();
        p.line_edge(&mut end, true);
        assert_eq!(end.cursor, 4);
        // The same offset reached by End (or Right) from the upper row stands after the hyphen.
        let mut d2 = draft("alte", 0);
        p.line_edge(&mut d2, true);
        assert_eq!((d2.cursor, d2.row_start), (2, None));
        assert_eq!(p.cursor(&d2), Some(upper));
        // A click on the lower row's first half is at its start; Down from above too.
        let at = p.offset_near_row(&d, 2.0, lower.1 + 2.0).unwrap();
        assert_eq!(at, (2, true));
        let mut d = draft("alte", 0);
        p.vertical(&mut d, 1, Some(0.0));
        assert_eq!((d.cursor, d.row_start), (2, Some(2)));
        assert_eq!(p.cursor(&d).map(|c| c.1), Some(lower.1));
    }

    #[test]
    fn cursor_sits_at_letter_edges() {
        let letters = page(&["ab cd"]);
        let p = Placement::find(&letters, &draft("ab cd", 0), 0.0).unwrap();
        // Start: left of "a".
        assert_eq!(p.cursor(&draft("ab cd", 0)), Some((0.0, 0.0, 12.0)));
        // After "b": right of "b".
        assert_eq!(p.cursor(&draft("ab cd", 2)), Some((20.0, 0.0, 12.0)));
        // After the space: left of "c".
        assert_eq!(p.cursor(&draft("ab cd", 3)), Some((30.0, 0.0, 12.0)));
        // End.
        assert_eq!(p.cursor(&draft("ab cd", 5)), Some((50.0, 0.0, 12.0)));
        // A space typed at the end moves a little further.
        assert_eq!(p.cursor(&draft("ab cd ", 6)), Some((53.0, 0.0, 12.0)));
    }

    #[test]
    fn a_cursor_past_the_letters_shown_stands_after_the_last() {
        // The page still shows "ab cd"; "ef" was typed since and is not drawn yet.
        let p = Placement::find(&page(&["ab cd"]), &draft("ab cd", 0), 0.0).unwrap();
        assert_eq!(p.cursor(&draft("ab cdef", 7)), Some((50.0, 0.0, 12.0)));
        assert_eq!(p.cursor(&draft("ab cdef", 6)), Some((50.0, 0.0, 12.0)));
        // Letters that are shown keep their places.
        assert_eq!(p.cursor(&draft("ab cdef", 2)), Some((20.0, 0.0, 12.0)));
    }

    #[test]
    fn clicking_puts_the_cursor_at_the_nearest_letter_edge() {
        let letters = page(&["ab", "cd"]);
        let mut d = draft("ab cd", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        d.cursor = p.offset_near(&d, 16.0, 25.0).unwrap();
        assert_eq!(d.cursor, 5);
        d.cursor = p.offset_near(&d, 4.0, 2.0).unwrap();
        assert_eq!(d.cursor, 0);
        d.cursor = p.offset_near(&d, 14.0, 2.0).unwrap();
        assert_eq!(d.cursor, 1);
    }

    #[test]
    fn a_click_right_of_a_picture_lands_in_the_rows_right_part() {
        // "ab" and "cd" share a row, split by a picture between x = 20 and 60; the text layer
        // gives them two lines at the same height.
        let mut letters = page(&["ab", "cd"]);
        for l in letters.iter_mut().filter(|l| l.line == 1) {
            l.rect = [l.rect[0] + 60.0, 0.0, l.rect[2] + 60.0, 12.0];
        }
        let mut d = draft("ab cd", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        d.cursor = p.offset_near(&d, 76.0, 6.0).unwrap();
        assert_eq!(d.cursor, 5);
        d.cursor = p.offset_near(&d, 4.0, 6.0).unwrap();
        assert_eq!(d.cursor, 0);
    }

    #[test]
    fn up_and_down_keep_the_column() {
        let letters = page(&["abc", "def"]);
        let mut d = draft("abc def", 1);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        p.vertical(&mut d, 1, None);
        assert_eq!(d.cursor, 5);
        p.vertical(&mut d, 1, None);
        assert_eq!(d.cursor, 7);
        p.vertical(&mut d, -1, None);
        assert_eq!(d.cursor, 3);
        p.vertical(&mut d, -1, None);
        assert_eq!(d.cursor, 0);
    }

    #[test]
    fn up_and_down_past_the_last_or_first_line_say_they_did_not_move_by_a_line() {
        let letters = page(&["abc", "def"]);
        let mut d = draft("abc def", 5);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        let v = p.vertical(&mut d, 1, None);
        assert!(!v.moved);
        assert_eq!(d.cursor, 7);
        let mut d = draft("abc def", 1);
        assert!(p.vertical(&mut d, 1, None).moved);
        let mut d = draft("abc def", 5);
        assert!(p.vertical(&mut d, -1, None).moved);
        let mut d = draft("abc def", 2);
        let v = p.vertical(&mut d, -1, None);
        assert!(!v.moved);
        assert_eq!(d.cursor, 0);
    }

    #[test]
    fn up_and_down_aim_for_the_goal_column_past_a_short_line() {
        let letters = page(&["abcdef", "g", "hijklm"]);
        let mut d = draft("abcdef g hijklm", 5);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        let v = p.vertical(&mut d, 1, None);
        assert_eq!(d.cursor, 8, "the short line's end");
        p.vertical(&mut d, 1, v.x);
        assert_eq!(d.cursor, 14, "back at the first column");
        let mut d = draft("abcdef g hijklm", 8);
        assert_eq!(p.vertical(&mut d, 1, None).x, Some(10.0));
        let mut d = draft("abcdef g hijklm", 8);
        p.vertical(&mut d, 1, Some(50.0));
        assert_eq!(d.cursor, 14);
    }

    #[test]
    fn home_and_end_go_to_the_line_edges() {
        let letters = page(&["abc", "def"]);
        let mut d = draft("abc def", 5);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        p.line_edge(&mut d, false);
        assert_eq!(d.cursor, 4);
        p.line_edge(&mut d, true);
        assert_eq!(d.cursor, 7);
    }

    #[test]
    fn a_ligature_is_split_into_its_letters() {
        use pdfcraft_render::TextGlyph;
        let glyph = TextGlyph {
            text: "fi".into(),
            rect: [0.0, 0.0, 10.0, 12.0],
            quad: [[0.0; 2]; 4],
            direction: [1.0, 0.0],
        };
        let text = PageText {
            glyphs: vec![glyph],
            line_of: vec![0],
            space_before: vec![false],
            truncated: false,
        };
        let letters = page_letters(&text);
        assert_eq!(letters.len(), 2);
        assert_eq!(letters[1].rect, [5.0, 0.0, 10.0, 12.0]);
    }

    fn plain(size: f64) -> Format {
        Format {
            size,
            ..Default::default()
        }
    }

    #[test]
    fn shift_moves_select_and_typing_replaces_the_selection() {
        let mut d = draft("one two", 4);
        d.extend(Draft::right);
        d.extend(Draft::right);
        assert_eq!(d.selected_text(), Some("tw"));
        d.extend(Draft::left);
        assert_eq!(d.selected_text(), Some("t"));
        d.insert("T");
        assert_eq!((d.text.as_str(), d.cursor, d.anchor), ("one Two", 5, None));
        d.extend(|d| d.cursor = 0);
        assert_eq!(d.selected_text(), Some("one T"));
        assert!(d.backspace());
        assert_eq!((d.text.as_str(), d.cursor), ("wo", 0));
    }

    #[test]
    fn left_and_right_end_a_selection_at_its_edges() {
        let mut d = draft("abcdef", 1);
        d.extend(|d| d.cursor = 4);
        d.left();
        assert_eq!((d.cursor, d.selection()), (1, None));
        d.extend(|d| d.cursor = 4);
        d.right();
        assert_eq!((d.cursor, d.selection()), (4, None));
    }

    #[test]
    fn a_double_click_selects_the_word() {
        let mut d = draft("say don't stop.", 6);
        d.select_word(6);
        assert_eq!(d.selected_text(), Some("don't"));
        d.select_word(14);
        assert_eq!(d.selected_text(), Some("stop"));
        d.select_word(3);
        assert_eq!(d.selected_text(), Some("say"));
        d.select_word(15);
        assert_eq!(d.selected_text(), Some("."));
    }

    #[test]
    fn formatting_changes_only_the_selection_and_gives_one_range_per_look() {
        let mut d = Draft::new("make it red".into(), vec![plain(11.0)]);
        assert!(!d.format(FormatChange::Bold), "nothing selected");
        d.anchor = Some(8);
        d.cursor = 11;
        assert!(d.format(FormatChange::Color([1.0, 0.0, 0.0])));
        assert!(d.format(FormatChange::Size(1.0)));
        assert!(d.format(FormatChange::Bold));
        assert_eq!(d.selection_style(), Some((true, false)));
        assert_eq!(
            d.ranges(),
            [StyleRange {
                range: 8..11,
                bold: Some(true),
                color: Some([1.0, 0.0, 0.0]),
                size: Some(12.0),
                ..Default::default()
            }]
        );
        // Bold again on the same selection takes it off.
        assert!(d.format(FormatChange::Bold));
        assert_eq!(d.selection_style(), Some((false, false)));
        assert_eq!(d.ranges()[0].bold, None);
    }

    #[test]
    fn typed_letters_look_like_the_letter_before() {
        let mut d = Draft::new("ab cd".into(), vec![plain(11.0)]);
        d.anchor = Some(0);
        d.cursor = 2;
        d.format(FormatChange::Italic);
        d.anchor = None;
        d.insert("x");
        assert_eq!(d.text, "abx cd");
        assert_eq!(
            d.ranges(),
            [StyleRange {
                range: 0..3,
                italic: Some(true),
                ..Default::default()
            }]
        );
        d.cursor = 0;
        d.insert("y");
        assert_eq!(
            d.ranges()[0].range,
            0..4,
            "at the start, like the letter after"
        );
    }

    #[test]
    fn bold_from_the_file_counts_for_the_selection_style() {
        let bold = Format {
            bold: true,
            ..plain(11.0)
        };
        let formats = formats_from_runs(
            "Head line body",
            "Head\nline body",
            &[(0..9, bold), (9..14, plain(11.0))],
        );
        let mut d = Draft::new("Head line body".into(), formats);
        d.anchor = Some(0);
        d.cursor = 9;
        assert_eq!(d.selection_style(), Some((true, false)));
        d.cursor = 14;
        assert_eq!(d.selection_style(), Some((false, false)));
        // Partly bold: Bold makes all of it bold; only "body" differs from the file.
        d.format(FormatChange::Bold);
        assert_eq!(d.selection_style(), Some((true, false)));
        let ranges = d.ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!(
            (ranges[0].range.clone(), ranges[0].bold),
            (10..14, Some(true))
        );
    }

    #[test]
    fn runs_are_matched_through_rewrapped_lines_and_hyphens() {
        let a = plain(10.0);
        let b = plain(14.0);
        // The editor text breaks "exam-ple" across two rows; the draft joins it.
        let formats = formats_from_runs(
            "an example",
            "an exam-\nple",
            &[(0..3, a.clone()), (3..13, b.clone())],
        );
        assert_eq!(
            formats,
            [
                a.clone(),
                a.clone(),
                a,
                b.clone(),
                b.clone(),
                b.clone(),
                b.clone(),
                b.clone(),
                b.clone(),
                b,
            ]
        );
    }

    #[test]
    fn the_selection_is_highlighted_line_by_line() {
        let letters = page(&["ab cd", "ef"]);
        let d = draft("ab cd ef", 0);
        let p = Placement::find(&letters, &d, 0.0).unwrap();
        assert_eq!(
            p.boxes(&d, 1..7),
            [[10.0, 0.0, 50.0, 12.0], [0.0, 20.0, 10.0, 32.0]]
        );
    }

    #[test]
    fn ligature_characters_are_written_out_as_letters() {
        assert_eq!(
            expand_ligatures("To\u{FB00}oli, \u{FB03}x \u{FB02}ow"),
            "Toffoli, ffix flow"
        );
        assert_eq!(expand_ligatures("plain"), "plain");
    }

    #[test]
    fn a_ligature_character_in_the_layer_is_split_among_its_letters() {
        use pdfcraft_render::TextGlyph;
        let glyph = |text: &str, x: f64| TextGlyph {
            text: text.into(),
            rect: [x as f32, 0.0, (x + 30.0) as f32, 12.0],
            quad: [[0.0; 2]; 4],
            direction: [1.0, 0.0],
        };
        let text = PageText {
            glyphs: vec![glyph("\u{FB03}", 0.0), glyph("x", 30.0)],
            line_of: vec![0, 0],
            space_before: vec![false, false],
            truncated: false,
        };
        let letters = page_letters(&text);
        let chars: String = letters.iter().map(|l| l.ch).collect();
        assert_eq!(chars, "ffix");
        assert_eq!(letters[1].rect, [10.0, 0.0, 20.0, 12.0]);
    }

    #[test]
    fn a_draft_with_written_out_ligatures_is_found_in_a_layer_listing_them_so() {
        let layer = page(&["Toffoli gates"]);
        let draft = draft(&expand_ligatures("To\u{FB00}oli gates"), 0);
        let found = Placement::find(&layer, &draft, 0.0).expect("found");
        assert_eq!(found.letters.len(), 12);
        // Between the two f's: after "Tof".
        let mut d = draft.clone();
        d.cursor = 3;
        assert_eq!(found.cursor(&d).map(|c| c.0), Some(30.0));
    }

    #[test]
    fn a_ligature_the_layer_lists_as_one_glyph_matches_the_draft() {
        use pdfcraft_render::TextGlyph;
        let mut glyphs = Vec::new();
        for (i, t) in ["a", "\u{FB01}", "b"].iter().enumerate() {
            glyphs.push(TextGlyph {
                text: (*t).into(),
                rect: [i as f32 * 20.0, 0.0, i as f32 * 20.0 + 20.0, 12.0],
                quad: [[0.0; 2]; 4],
                direction: [1.0, 0.0],
            });
        }
        let text = PageText {
            line_of: vec![0; 3],
            space_before: vec![false; 3],
            glyphs,
            truncated: false,
        };
        let letters = page_letters(&text);
        let found = Placement::find(&letters, &draft("afib", 2), 0.0).expect("found");
        // Cursor after the "f" of the ligature: halfway through the glyph.
        assert_eq!(found.cursor(&draft("afib", 2)).map(|c| c.0), Some(30.0));
    }

    #[test]
    fn an_accent_drawn_apart_and_a_dotless_i_match_the_accented_letter() {
        // TeX: "na", diaeresis, dotless i, "ve".
        let layer = page(&["na\u{A8}\u{131}ve"]);
        let draft = draft("na\u{EF}ve", 0);
        let found = Placement::find(&layer, &draft, 0.0).expect("found");
        assert_eq!(found.letters.len(), 5);
        // A combining accent in the draft is skipped the same way.
        let combined = self::draft("nai\u{308}ve", 0);
        assert_eq!(
            Placement::find(&layer, &combined, 0.0).map(|p| p.letters.len()),
            Some(5)
        );
    }

    #[test]
    fn a_gap_is_underlined_only_between_two_underlined_words() {
        let plain = Format::default();
        let line = Format {
            underline: true,
            ..Format::default()
        };
        let runs = [(0..1, plain.clone()), (2..5, line), (6..7, plain)];
        let formats = formats_from_runs("a b c d", "a b c d", &runs);
        let under: Vec<bool> = formats.iter().map(|f| f.underline).collect();
        assert_eq!(under, [false, false, true, true, true, false, false]);
    }

    #[test]
    fn formats_follow_a_ligature_character_in_the_editor_text() {
        let a = Format {
            bold: false,
            ..plain(10.0)
        };
        let b = Format {
            bold: true,
            ..a.clone()
        };
        // Editor text "o\u{FB03}ce x": the ligature is three letters of the draft.
        let formats = formats_from_runs("office x", "o\u{FB03}ce x", &[(0..6, a), (6..7, b)]);
        assert_eq!(formats.len(), 8);
        assert!(!formats[3].bold && !formats[6].bold && formats[7].bold);
    }

    #[test]
    fn each_character_gets_the_font_of_its_run() {
        // "Simple" in Times, the rest in Helvetica; the space takes the font before it.
        let runs = [
            (0..6, "Times-Roman".to_string()),
            (6..17, "Helvetica".to_string()),
        ];
        let faces = looks_from_runs("Simple Many here", "Simple Many here", &runs);
        assert_eq!(faces.len(), 16);
        assert_eq!(faces[0], "Times-Roman");
        assert_eq!(faces[5], "Times-Roman");
        assert_eq!(faces[6], "Times-Roman");
        assert_eq!(faces[7], "Helvetica");
        assert_eq!(faces[15], "Helvetica");
    }

    #[test]
    fn runs_in_order_and_out_of_order_give_the_same_looks() {
        // Rows in order with gaps between them (line breaks the runs leave out), and the same
        // runs listed out of order, which are searched one by one.
        let text = "aa bb cc dd ee";
        let ordered = [
            (0..2, 1u8),
            (3..5, 2),
            (5..5, 3),
            (6..8, 4),
            (9..11, 5),
            (12..14, 6),
        ];
        let mut shuffled = ordered.to_vec();
        shuffled.swap(0, 4);
        shuffled.swap(1, 3);
        let fast = looks_from_runs(text, text, &ordered);
        let slow: Vec<u8> = text
            .char_indices()
            .map(|(at, _)| {
                ordered
                    .iter()
                    .find(|(r, _)| r.contains(&at))
                    .or_else(|| ordered.iter().rev().find(|(r, _)| r.start <= at))
                    .map_or(0, |(_, f)| *f)
            })
            .collect();
        // Spaces take the look before them, as both ways do.
        let letters: Vec<(u8, u8)> = text
            .chars()
            .zip(fast.iter().zip(&slow))
            .filter(|(c, _)| !c.is_whitespace())
            .map(|(_, (a, b))| (*a, *b))
            .collect();
        assert!(letters.iter().all(|(a, b)| a == b), "{letters:?}");
        assert_eq!(fast, looks_from_runs(text, text, &shuffled));
    }

    /// A preview of `draft` over the page showing `shown` ("abc def" style rows from `page`);
    /// letters the paragraph does not show are 7 points wide.
    fn preview_of(lines: &[&str], shown: &Draft, draft: &Draft) -> Option<Preview> {
        let p = Placement::find(&page(lines), shown, 0.0).unwrap();
        p.preview(shown, draft, &|_, _| 7.0)
    }

    #[test]
    fn a_typed_letter_moves_the_rest_of_the_row_by_its_width() {
        let shown = draft("abc def", 2);
        let mut d = shown.clone();
        d.insert("e");
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!(
            (p.start, p.rest, p.row_end, p.shift),
            (20.0, 20.0, 70.0, 10.0)
        );
        // The "e" of "def" is copied.
        assert_eq!(
            p.glyphs,
            vec![PreviewGlyph::Copy {
                from: [50.0, 0.0, 60.0, 12.0],
                x: 20.0,
                ch: 'e',
                format: Format::default()
            }]
        );
        assert_eq!(p.cursor, Some((30.0, 0.0, 12.0)));
        assert_eq!((p.top, p.bottom, p.em), (0.0, 12.0, [0.0, 12.0]));
    }

    #[test]
    fn a_line_break_typed_or_taken_out_is_not_previewed_as_a_letter() {
        // Shift+Enter in the middle of a row: the engine moves the rest of the row to a new
        // row, the picture must not show the rest moved by a space's width meanwhile.
        let shown = draft("abc def", 4);
        let mut d = shown.clone();
        d.insert(LINE_BREAK);
        assert!(d.breaks_differ(&shown));
        assert_eq!(preview_of(&["abc def"], &shown, &d), None);
        // And back: the break taken out again.
        assert_eq!(preview_of(&["abc", "def"], &d, &shown), None);
        // A letter typed after it is still previewed.
        let mut letter = shown.clone();
        letter.insert("e");
        assert!(!letter.breaks_differ(&shown));
        assert!(preview_of(&["abc def"], &shown, &letter).is_some());
    }

    #[test]
    fn several_letters_typed_before_the_engine_draws_are_previewed_together() {
        let shown = draft("abc def", 3);
        let mut d = shown.clone();
        d.insert("f");
        d.insert("z");
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!(p.shift, 17.0);
        assert_eq!(p.glyphs.len(), 2);
        assert_eq!(
            p.glyphs[1],
            PreviewGlyph::Draw {
                ch: 'z',
                format: Format::default(),
                x: 40.0
            }
        );
        assert_eq!(p.cursor, Some((47.0, 0.0, 12.0)));
    }

    #[test]
    fn a_removed_letter_pulls_the_rest_of_the_row_back() {
        let shown = draft("abc def", 3);
        let mut d = shown.clone();
        assert!(d.backspace());
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!((p.start, p.rest, p.shift), (20.0, 30.0, -10.0));
        assert!(p.glyphs.is_empty());
        assert_eq!(p.cursor, Some((20.0, 0.0, 12.0)));
        // Delete takes the letter after the cursor the same way.
        let mut d = draft("abc def", 4);
        assert!(d.delete());
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!((p.start, p.rest, p.shift), (40.0, 50.0, -10.0));
    }

    #[test]
    fn a_letter_typed_after_the_space_at_a_rows_end_is_previewed_there() {
        // Without this the cursor went back to the last word until the engine drew the letter.
        let shown = draft("ab cd ", 6);
        let mut d = shown.clone();
        d.insert("e");
        let p = preview_of(&["ab cd "], &shown, &d).unwrap();
        assert!(matches!(p.glyphs[..], [PreviewGlyph::Draw { x, .. }] if x == 60.0));
        assert_eq!(p.cursor, Some((67.0, 0.0, 12.0)));
        // Two spaces the page does not have: a quarter of a line each.
        let shown = draft("ab  ", 4);
        let mut d = shown.clone();
        d.insert("e");
        let p = preview_of(&["ab"], &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((33.0, 0.0, 12.0)));
    }

    #[test]
    fn the_cursor_moves_on_at_every_space_typed_at_the_end() {
        let p = Placement::find(&page(&["ab"]), &draft("ab", 2), 0.0).unwrap();
        let x = |text: &str| p.cursor(&draft(text, text.len())).unwrap().0;
        assert_eq!([x("ab"), x("ab "), x("ab  ")], [20.0, 23.0, 26.0]);
        // Where the page has them, they tell the place themselves.
        let p = Placement::find(&page(&["ab -"]), &draft("ab -", 4), 0.0).unwrap();
        let x = |text: &str| p.cursor(&draft(text, text.len())).unwrap().0;
        assert_eq!([x("ab"), x("ab "), x("ab -")], [20.0, 30.0, 40.0]);
    }

    #[test]
    fn a_letter_typed_after_a_hyphen_goes_on_behind_it() {
        let shown = draft("ab-", 3);
        let mut d = shown.clone();
        d.insert("c");
        let p = preview_of(&["ab-"], &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((37.0, 0.0, 12.0)));
        // The row below does not change that.
        let shown = draft("ab-\nde", 3);
        let mut d = shown.clone();
        d.insert("c");
        let p = preview_of(&["ab-", "de"], &shown, &d).unwrap();
        assert_eq!((p.start, p.em), (30.0, [0.0, 12.0]));
    }

    #[test]
    fn a_word_typed_between_two_spaces_goes_between_them() {
        // "ab" and a space were typed before " cd": the cursor is not at "cd" yet.
        let shown = draft("ab  cd", 3);
        let p = Placement::find(&page(&["ab  cd"]), &shown, 0.0).unwrap();
        assert_eq!(p.cursor(&shown), Some((30.0, 0.0, 12.0)));
        let mut d = shown.clone();
        d.insert("x");
        let p = preview_of(&["ab  cd"], &shown, &d).unwrap();
        assert_eq!((p.start, p.rest, p.shift), (30.0, 30.0, 7.0));
        assert_eq!(p.cursor, Some((37.0, 0.0, 12.0)));
        // The space itself is typed before the one that is there, also at a row's end.
        let shown = draft("ab cd", 2);
        let mut d = shown.clone();
        d.insert(" ");
        let p = preview_of(&["ab cd"], &shown, &d).unwrap();
        assert_eq!((p.start, p.cursor), (20.0, Some((30.0, 0.0, 12.0))));
        let p = preview_of(&["ab", "cd"], &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((27.0, 0.0, 12.0)));
        // A hyphen at a row's end: the cursor stays on that row, also for the next letter.
        let shown = draft("ab- cd", 3);
        let rows = ["ab-", "cd"];
        let p = Placement::find(&page(&rows), &shown, 0.0).unwrap();
        assert_eq!(p.cursor(&shown), Some((30.0, 0.0, 12.0)));
        let mut d = shown.clone();
        d.insert("x");
        let p = preview_of(&rows, &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((37.0, 0.0, 12.0)));
    }

    #[test]
    fn empty_lines_have_their_place_between_the_rows_of_letters() {
        // Two empty lines between two rows 60 points apart: each line is 20 high.
        let mut rows = page(&["ab", "", "", "cd"]);
        let text = "ab\n\n\ncd";
        let place = |rows: &[Letter], text: &str, at: usize| {
            let d = draft(text, at);
            let p = Placement::find(rows, &d, 0.0).unwrap();
            p.cursor(&d)
                .map(|(x, top, _)| (x, (top * 10.0).round() / 10.0))
        };
        assert_eq!(place(&rows, text, 3), Some((0.0, 20.0)));
        assert_eq!(place(&rows, text, 4), Some((0.0, 40.0)));
        assert_eq!(place(&rows, text, 5), Some((0.0, 60.0)));
        // One removed, which the page still shows: the line above stays where it is.
        let p = Placement::find(&rows, &draft(text, 0), 0.0).unwrap();
        assert_eq!(p.cursor(&draft("ab\n\ncd", 3)), Some((0.0, 20.0, 32.0)));
        // Those at the end go on at the same distance.
        let text = "ab\n\n\ncd\n\n";
        assert_eq!(place(&rows, text, text.len()), Some((0.0, 100.0)));
        // A click on one puts the cursor there.
        let d = draft("ab\n\n\ncd", 0);
        let p = Placement::find(&rows, &d, 0.0).unwrap();
        assert_eq!(p.offset_near(&d, 50.0, 26.0), Some(3));
        assert_eq!(p.offset_near(&d, 50.0, 46.0), Some(4));
        assert_eq!(p.offset_near(&d, 50.0, 66.0), Some(7));
        assert_eq!(p.offset_near(&d, 50.0, 6.0), Some(2));
        // One row of letters only: lines of 1.2 times their size.
        rows.truncate(2);
        assert_eq!(place(&rows, "ab\n", 3), Some((0.0, 14.4)));
    }

    #[test]
    fn a_letter_typed_on_an_empty_line_is_previewed_there() {
        let rows = ["ab", "", "", "cd"];
        let shown = draft("ab\n\n\ncd", 4);
        let mut d = shown.clone();
        d.insert("x");
        let p = preview_of(&rows, &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((7.0, 40.0, 52.0)));
        assert_eq!((p.top, p.shift, p.rest), (40.0, 7.0, p.row_end));
        // Also when the page does not show the new line yet.
        let shown = draft("ab", 2);
        let mut d = shown.clone();
        d.insert("\nx");
        let p = Placement::find(&page(&["ab"]), &shown, 0.0).unwrap();
        assert_eq!(p.cursor(&d).map(|c| (c.0, c.1.round())), Some((0.0, 14.0)));
    }

    #[test]
    fn only_a_paragraph_of_several_rows_has_an_edge_to_cut_the_rest_at() {
        let limit = |rows: &[&str], text: &str| {
            let shown = draft(text, 1);
            let mut d = shown.clone();
            d.insert("x");
            preview_of(rows, &shown, &d).unwrap().limit
        };
        assert_eq!(limit(&["ab cd"], "ab cd"), f64::INFINITY);
        assert_eq!(limit(&["ab cd", "ef"], "ab cd ef"), 50.0);
    }

    #[test]
    fn the_word_being_typed_is_told_from_the_finished_ones() {
        let written = |text: &str, word: Range<usize>| being_written(text, &word, text.len());
        assert!(written("a wor", 2..5));
        assert!(written("a don'", 2..5));
        assert!(!written("a wor ", 2..5));
        assert!(!written("a wor.", 2..5));
        // Typed just before a word that is already there.
        assert!(!being_written("a wor", &(2..5), 2));
    }

    #[test]
    fn words_a_change_does_not_reach_are_found_in_the_text_before_it() {
        let at = |old, new, range| unchanged_range(old, new, &range);
        assert_eq!(at("ğa cd", "ğa b cd", 0..3), Some(0..3));
        assert_eq!(at("ğa cd", "ğa b cd", 6..8), Some(4..6));
        assert_eq!(at("ğa cd", "ğa b cd", 4..5), None);
        // The end of a word typed on, and the same word once a space follows it.
        assert_eq!(at("ab c", "ab cd", 3..5), None);
        assert_eq!(at("ab cd", "ab cd ", 3..5), Some(3..5));
        // A repeated letter counts once.
        assert_eq!(at("aa", "aaa", 0..3), None);
    }

    #[test]
    fn a_words_box_moves_with_the_rest_of_its_row() {
        let shown = draft("ab cd ef", 5);
        let mut d = shown.clone();
        d.insert("z");
        let p = preview_of(&["ab cd", "ef"], &shown, &d).unwrap();
        assert_eq!(p.moved([0.0, 0.0, 20.0, 12.0]), [0.0, 0.0, 20.0, 12.0]);
        assert_eq!(p.moved([0.0, 20.0, 20.0, 32.0]), [0.0, 20.0, 20.0, 32.0]);
        let shown = draft("ab cd", 2);
        let mut d = shown.clone();
        assert!(d.backspace());
        let p = preview_of(&["ab cd"], &shown, &d).unwrap();
        assert_eq!(p.moved([30.0, 0.0, 50.0, 12.0]), [20.0, 0.0, 40.0, 12.0]);
    }

    #[test]
    fn a_justified_row_keeps_its_edges_and_spreads_a_removed_letter_over_its_spaces() {
        // Two rows reach the right edge: the paragraph is justified.
        let rows = ["ab cd ef", "gh ij kl", "m"];
        let shown = draft("ab cd ef gh ij kl m", 2);
        let mut d = shown.clone();
        assert!(d.backspace());
        let s = preview_of(&rows, &shown, &d).unwrap().spread.unwrap();
        // The two spaces get 5 wider each: "cd" moves back by 5, "ef" stays at the edge.
        let round = |v: f64| (v * 1000.0).round() / 1000.0;
        let pieces: Vec<_> = s
            .pieces
            .iter()
            .map(|&([a, b], dx)| ([round(a), round(b)], dx))
            .collect();
        assert_eq!(
            pieces,
            vec![
                ([-1.8, 10.0], 0.0),
                ([20.0, 25.0], -10.0),
                ([25.0, 55.0], -5.0),
                ([55.0, 81.8], 0.0),
            ]
        );
        assert_eq!(s.fill.map(round), [10.0, 81.8]);
        assert_eq!(s.lead, 0.0);
        // A letter typed in the middle word: the first word stays, the spaces get narrower.
        let shown = draft("ab cd ef gh ij kl m", 4);
        let mut d = shown.clone();
        d.insert("x");
        let p = preview_of(&rows, &shown, &d).unwrap();
        let s = p.spread.unwrap();
        assert_eq!(s.lead, -3.5);
        assert!(matches!(p.glyphs[..], [PreviewGlyph::Draw { x, .. }] if x == 36.5));
        assert_eq!(p.cursor, Some((43.5, 0.0, 12.0)));
        assert_eq!(s.moved(75.0), 75.0);
    }

    #[test]
    fn rows_that_are_not_justified_move_only_after_the_change() {
        // Ragged rows with even spaces: left aligned.
        let shown = draft("ab cd ef gh ij m", 2);
        let mut d = shown.clone();
        assert!(d.backspace());
        let p = preview_of(&["ab cd ef", "gh ij", "m"], &shown, &d).unwrap();
        assert_eq!((p.spread, p.shift), (None, -10.0));
        // The paragraph's last row is not stretched.
        let shown = draft("ab cd ef gh ij kl", 13);
        let mut d = shown.clone();
        assert!(d.backspace());
        assert_eq!(
            preview_of(&["ab cd ef", "gh ij kl"], &shown, &d)
                .unwrap()
                .spread,
            None
        );
    }

    #[test]
    fn a_justified_row_keeps_its_edges_when_a_space_is_removed_or_typed() {
        let rows = ["ab cd ef", "gh ij kl", "m"];
        // The space before "cd" removed: the one space left takes up its width, "ef" stays.
        let shown = draft("ab cd ef gh ij kl m", 3);
        let mut d = shown.clone();
        assert!(d.backspace());
        let p = preview_of(&rows, &shown, &d).unwrap();
        let s = p.spread.unwrap();
        assert_eq!(
            (s.moved(5.0), s.moved(35.0), s.moved(75.0)),
            (5.0, 25.0, 75.0)
        );
        assert_eq!(p.cursor, Some((20.0, 0.0, 12.0)));
        // Two keys before the engine draws: the space and the "b" before it.
        assert!(d.backspace());
        let s = preview_of(&rows, &shown, &d).unwrap().spread.unwrap();
        assert_eq!((s.moved(35.0), s.moved(75.0)), (15.0, 75.0));
        // A space typed in "cd": the three spaces share the width of the two.
        let shown = draft("ab cd ef gh ij kl m", 4);
        let mut d = shown.clone();
        d.insert(" ");
        let p = preview_of(&rows, &shown, &d).unwrap();
        let s = p.spread.unwrap();
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} is not {b}");
        near(s.moved(30.0), 30.0 - 10.0 / 3.0);
        near(s.moved(50.0), 50.0 + 10.0 / 3.0);
        near(s.moved(75.0), 75.0);
        near(p.cursor.unwrap().0, 40.0 + 10.0 / 3.0);
        // With a letter behind it, typed before the engine draws: it stands behind the space.
        let shown = draft("ab cd ef gh ij kl mn op q", 4);
        let mut d = shown.clone();
        d.insert(" ");
        d.insert("x");
        let p = preview_of(&["ab cd ef gh", "ij kl mn op", "q"], &shown, &d).unwrap();
        let s = p.spread.unwrap();
        near(s.moved(105.0), 105.0);
        let PreviewGlyph::Draw { x, .. } = p.glyphs[0] else {
            panic!("the x is not drawn");
        };
        near(x + 7.0, p.cursor.unwrap().0);
        near(x + 7.0, s.pieces[2].0[0] + s.pieces[2].1);
        // At the row's end a space stretches nothing.
        let shown = draft("ab cd ef gh ij kl m", 8);
        let mut d = shown.clone();
        d.insert(" ");
        let p = preview_of(&rows, &shown, &d);
        assert_eq!(p.and_then(|p| p.spread), None);
    }

    #[test]
    fn a_space_is_as_wide_as_the_gap_between_words() {
        // Removing the space closes the gap.
        let shown = draft("abc def", 4);
        let mut d = shown.clone();
        assert!(d.backspace());
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!((p.start, p.rest, p.shift), (30.0, 40.0, -10.0));
        // One of two spaces: which part of the gap it is the letters do not tell.
        let shown = draft("abc  def", 5);
        let mut d = shown.clone();
        assert!(d.backspace());
        assert_eq!(preview_of(&["abc  def"], &shown, &d), None);
        // A typed space is as wide as the narrowest gap between words.
        let shown = draft("ab cd  ef", 1);
        let mut d = shown.clone();
        d.insert(" ");
        let p = preview_of(&["ab cd  ef"], &shown, &d).unwrap();
        assert_eq!(p.shift, 10.0);
        assert!(p.glyphs.is_empty());
    }

    #[test]
    fn the_background_under_typed_letters_is_the_nearest_gap_between_words() {
        // Gaps: between "b" and "c" (20 to 30), between "d" and "e" (50 to 70); the middle
        // half of each is taken.
        let shown = draft("ab cd  ef", 1);
        let mut d = shown.clone();
        d.insert("a");
        let p = preview_of(&["ab cd  ef"], &shown, &d).unwrap();
        assert_eq!(p.gap, Some([22.5, 27.5]));
        let shown = draft("ab cd  ef", 9);
        let mut d = shown.clone();
        d.insert("a");
        let p = preview_of(&["ab cd  ef"], &shown, &d).unwrap();
        assert_eq!(p.gap, Some([55.0, 65.0]));
        // A row of one word has none, even when another row does.
        let shown = draft("abc de", 1);
        let mut d = shown.clone();
        d.insert("a");
        let p = preview_of(&["abc", "d e"], &shown, &d).unwrap();
        assert_eq!(p.gap, None);
    }

    #[test]
    fn a_typed_letter_is_copied_from_its_own_row_when_it_can_be() {
        // "e" is on both rows; typed in the second, the second row's "e" is copied.
        let shown = draft("ye abe cd", 4);
        let mut d = shown.clone();
        d.insert("e");
        let p = preview_of(&["ye", "abe cd"], &shown, &d).unwrap();
        assert!(matches!(
            p.glyphs[..],
            [PreviewGlyph::Copy {
                from: [20.0, 20.0, 30.0, 32.0],
                ch: 'e',
                ..
            }]
        ));
        // Typed in the first row, the first row's.
        let shown = draft("ye abe cd", 1);
        let mut d = shown.clone();
        d.insert("e");
        let p = preview_of(&["ye", "abe cd"], &shown, &d).unwrap();
        assert!(matches!(
            p.glyphs[..],
            [PreviewGlyph::Copy {
                from: [10.0, 0.0, 20.0, 12.0],
                ..
            }]
        ));
    }

    #[test]
    fn typing_at_the_start_of_a_row_previews_on_that_row() {
        let shown = draft("abc def", 4);
        let mut d = shown.clone();
        d.insert("a");
        let p = preview_of(&["abc", "def"], &shown, &d).unwrap();
        assert_eq!(
            (p.start, p.row_end, p.top, p.shift),
            (0.0, 30.0, 20.0, 10.0)
        );
        // At the end of the first row nothing follows on it.
        let shown = draft("abc def", 3);
        let mut d = shown.clone();
        d.insert("a");
        let p = preview_of(&["abc", "def"], &shown, &d).unwrap();
        assert_eq!((p.start, p.rest, p.row_end, p.top), (30.0, 30.0, 30.0, 0.0));
    }

    #[test]
    fn a_cursor_after_the_change_on_its_row_moves_with_it() {
        let shown = draft("abc def", 0);
        let mut d = shown.clone();
        d.insert("a");
        d.cursor = d.text.len();
        let p = preview_of(&["abc def"], &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((80.0, 0.0, 12.0)));
        // On another row it stays.
        let p = preview_of(&["abc", "def"], &shown, &d).unwrap();
        assert_eq!(p.cursor, Some((30.0, 20.0, 32.0)));
    }

    #[test]
    fn what_cannot_be_previewed_soundly_is_not() {
        let rows = ["abc", "def"];
        let shown = draft("abc def", 4);
        // Nothing changed.
        assert_eq!(preview_of(&rows, &shown, &shown), None);
        // The space between two rows removed: the rows join, which only the engine can show.
        let mut d = shown.clone();
        assert!(d.backspace());
        assert_eq!(preview_of(&rows, &shown, &d), None);
        // A selection across rows removed.
        let mut d = shown.clone();
        d.cursor = 2;
        d.extend(|d| d.cursor = 5);
        let mut removed = d.clone();
        assert!(removed.backspace());
        assert_eq!(preview_of(&rows, &shown, &removed), None);
        // While text is selected.
        assert_eq!(preview_of(&rows, &shown, &d), None);
        // A change of formatting.
        let plain = Draft::new("abc def".into(), vec![Format::default(); 7]);
        let mut bold = plain.clone();
        bold.cursor = 0;
        bold.extend(|d| d.cursor = 3);
        assert!(bold.format(FormatChange::Bold));
        bold.anchor = None;
        assert_eq!(preview_of(&rows, &plain, &bold), None);
        // A typed letter takes the look of the one before it, so a bold letter is copied
        // only from bold ones: here it is drawn.
        let mut typed = bold.clone();
        typed.cursor = 3;
        typed.insert("a");
        let p = preview_of(&["abc", "def"], &bold, &typed).unwrap();
        assert!(matches!(p.glyphs[..], [PreviewGlyph::Copy { .. }]));
        let mut typed = bold.clone();
        typed.cursor = 7;
        typed.insert("a");
        let p = preview_of(&["abc", "def"], &bold, &typed).unwrap();
        assert!(matches!(p.glyphs[..], [PreviewGlyph::Draw { ch: 'a', .. }]));
    }

    #[test]
    fn a_font_name_is_shown_with_its_spaces() {
        assert_eq!(readable_font("TimesNewRoman"), "Times New Roman");
        assert_eq!(readable_font("Open Sans"), "Open Sans");
        assert_eq!(readable_font("Arial"), "Arial");
        assert_eq!(readable_font("CMR10"), "CMR10");
    }

    #[test]
    fn the_font_family_is_the_pdf_font_name_without_tag_and_style() {
        assert_eq!(font_family("ABCDEF+OpenSans-Bold"), "OpenSans");
        assert_eq!(font_family("TimesNewRomanPSMT"), "TimesNewRoman");
        assert_eq!(font_family("Arial,BoldItalic"), "Arial");
        assert_eq!(font_family("NotoSerif"), "NotoSerif");
        assert_eq!(font_family("abc+Font"), "abc+Font");
        assert_eq!(font_family(""), "");
    }

    #[test]
    fn enter_auto_continues_and_terminates_bullet_and_numbered_lists() {
        let mut d = draft("• First", "• First".len());
        d.insert_newline();
        assert_eq!(d.text, "• First\n• ");
        d.insert("Second");
        assert_eq!(d.text, "• First\n• Second");
        // Enter on empty bullet line ends the list cleanly.
        d.insert_newline();
        assert_eq!(d.text, "• First\n• Second\n• ");
        d.insert_newline();
        assert_eq!(d.text, "• First\n• Second\n");

        // Numbered list auto-increments and terminates on empty item.
        let mut n = draft("1. Alpha", "1. Alpha".len());
        n.insert_newline();
        assert_eq!(n.text, "1. Alpha\n2. ");
        n.insert("Beta");
        n.insert_newline();
        assert_eq!(n.text, "1. Alpha\n2. Beta\n3. ");
        n.insert_newline();
        assert_eq!(n.text, "1. Alpha\n2. Beta\n");

        // Shift+Enter inserts a line break inside the paragraph, without list continuation.
        let mut s = draft("• Item", "• Item".len());
        s.insert_soft_newline();
        assert_eq!(s.text, "• Item\u{2028}");
    }

    #[test]
    fn an_arrow_opens_a_list_item_as_a_bullet_does() {
        let mut d = draft("➡ First", "➡ First".len());
        assert!(d.active_style().bullet_list);
        assert_eq!(d.list_kind(), Some(false));
        d.insert_newline();
        assert_eq!(d.text, "➡ First\n➡ ");
        d.insert_newline();
        assert_eq!(d.text, "➡ First\n");
        // Right after the arrow, the item moves down whole and leaves an empty one.
        let mut d = draft("➡ Item", "➡ ".len());
        d.insert_newline();
        assert_eq!(d.text, "➡ \n➡ Item");
        assert_eq!(d.cursor, "➡ \n➡ ".len());
        // An arrow inside a sentence is none.
        assert_eq!(Draft::list_prefix_len("A ➡ B"), None);
        assert_eq!(Draft::list_prefix_len("➡B"), None);
    }

    #[test]
    fn enter_in_the_middle_of_a_list_item_makes_the_next_item_of_the_rest() {
        // The spaces where the line breaks stay with neither item.
        let mut d = draft("• First part and the rest", "• First part".len());
        assert_eq!(d.list_item_with_text(), Some("• ".len()));
        d.insert_newline();
        assert_eq!(d.text, "• First part\n• and the rest");
        assert_eq!(d.cursor, "• First part\n• ".len());
        // Enter inside the marker or before the first word splits behind the marker.
        let mut d = draft("1. Word", 1);
        d.insert_newline();
        assert_eq!(d.text, "1. \n2. Word");
        // An item with no text, or a paragraph that is no list item, is no list to go on with.
        assert_eq!(draft("• ", "• ".len()).list_item_with_text(), None);
        assert_eq!(draft("Plain text", 3).list_item_with_text(), None);
        assert_eq!(draft("• a\n• b", 3).list_item_with_text(), None);
        assert_eq!(Draft::list_prefix_len("12. Twelve"), Some(4));
        assert_eq!(Draft::list_prefix_len("12.Twelve"), None);
        // Books set a tab after the marker.
        assert_eq!(Draft::list_prefix_len("2.\tTwo"), Some(3));
        assert_eq!(Draft::list_prefix_len("•\tItem"), Some("•\t".len()));
        assert_eq!(next_list_marker("2.\t"), "3.\t");
        assert_eq!(next_list_marker("•\t"), "•\t");
        assert_eq!(next_list_marker("9. "), "10. ");
    }

    #[test]
    fn the_alignment_the_page_has_is_shown_and_choosing_it_changes_nothing() {
        use pdfcraft_engine::TextAlign;
        let mut d = draft("Justified words", 0);
        d.shown_align = Some(TextAlign::Justify);
        assert_eq!(d.active_style().align, Some(TextAlign::Justify));
        assert_eq!(
            d.format_or_pending(&FormatChange::Align(TextAlign::Justify)),
            FormatOutcome::NoOp
        );
        assert!(!d.has_block_style_changes());
        // Another choice is an override; choosing the page's own again takes it back.
        assert_eq!(
            d.format_or_pending(&FormatChange::Align(TextAlign::Center)),
            FormatOutcome::ChangedText
        );
        assert_eq!(d.active_style().align, Some(TextAlign::Center));
        assert_eq!(
            d.format_or_pending(&FormatChange::Align(TextAlign::Justify)),
            FormatOutcome::ChangedText
        );
        assert!(!d.has_block_style_changes());
        assert_eq!(d.active_style().align, Some(TextAlign::Justify));
    }

    #[test]
    fn a_numbered_item_is_renumbered_and_the_rest_stays() {
        let d = draft("3. Three", 4);
        assert_eq!(d.list_number(), Some(3));
        let d = d.renumbered(4).unwrap();
        assert_eq!(d.text, "4. Three");
        assert_eq!(draft("9. Nine", 0).renumbered(10).unwrap().text, "10. Nine");
        assert_eq!(draft("• Bullet", 0).list_number(), None);
        assert!(draft("Plain", 0).renumbered(2).is_none());
    }

    #[test]
    fn a_list_marker_is_put_at_the_start_of_the_paragraph_taken_away_or_changed() {
        // The cursor, in the middle of a long paragraph, keeps its letter.
        let mut d = draft("Some words of one paragraph", "Some wor".len());
        assert_eq!(d.list_kind(), None);
        d.set_list_marker(Some("• "));
        assert_eq!(d.text, "• Some words of one paragraph");
        assert_eq!(d.cursor, "• Some wor".len());
        assert_eq!(d.list_kind(), Some(false));
        d.set_list_marker(Some("3. "));
        assert_eq!(d.text, "3. Some words of one paragraph");
        assert_eq!(d.cursor, "3. Some wor".len());
        assert_eq!(d.list_kind(), Some(true));
        d.set_list_marker(None);
        assert_eq!(d.text, "Some words of one paragraph");
        assert_eq!(d.cursor, "Some wor".len());
        // The formats keep one to a letter.
        assert_eq!(d.formats.len(), d.text.chars().count());
    }

    #[test]
    fn smart_backspace_removes_empty_list_marker_in_one_step() {
        let mut d = draft("• ", "• ".len());
        assert!(d.backspace_smart());
        assert_eq!(d.text, "");
        assert_eq!(d.cursor, 0);

        let mut n = draft("1. ", "1. ".len());
        assert!(n.backspace_smart());
        assert_eq!(n.text, "");
        assert_eq!(n.cursor, 0);
    }

    #[test]
    fn backspace_in_or_before_the_marker_of_an_item_with_text_takes_the_marker_away() {
        // After the marker, in it, and before it: the marker goes, the text stays.
        for at in ["• ".len(), "•".len(), 0] {
            let mut d = draft("• Item text", at);
            assert!(d.in_list_marker());
            assert!(d.backspace_smart());
            assert_eq!((d.text.as_str(), d.cursor), ("Item text", 0), "from {at}");
            assert!(!d.in_list_marker());
        }
        // In the text, Backspace deletes a letter as always.
        let mut d = draft("• Item text", "• It".len());
        assert!(!d.in_list_marker());
        assert!(d.backspace_smart());
        assert_eq!(d.text, "• Iem text");
        // A later line of a draft: at its start Backspace joins it to the line before.
        let mut d = draft("• a\n• b", "• a\n".len());
        assert!(d.backspace_smart());
        assert_eq!(d.text, "• a• b");
    }

    #[test]
    fn a_paragraph_format_knows_the_lines_it_is_not_meant_for() {
        let mut d = Draft::new("Title\nBody\n\n".into(), vec![Format::default()]);
        d.cursor = 2;
        assert!(d.has_other_lines());
        assert_eq!(d.on_trailing_empty_line(), None);
        d.anchor = Some(0);
        d.cursor = "Title\nBo".len();
        assert!(!d.has_other_lines());
        d.anchor = None;
        d.cursor = d.text.len();
        assert!(d.has_other_lines());
        assert_eq!(d.on_trailing_empty_line(), Some(2));
        let one = Draft::new("Alone".into(), vec![Format::default()]);
        assert!(!one.has_other_lines());
    }

    #[test]
    fn tab_and_shift_tab_indent_and_outdent_normal_and_list_lines() {
        let mut d = draft("hello", 0);
        assert!(d.tab(false));
        assert_eq!(d.text, "    hello");
        assert_eq!(d.cursor, 4);
        assert!(d.tab(true));
        assert_eq!(d.text, "hello");
        assert_eq!(d.cursor, 0);

        // On a list line, Tab indents the list prefix even when cursor is inside the text.
        let mut list = draft("• Item", "• Item".len());
        assert!(list.tab(false));
        assert_eq!(list.text, "    • Item");
        assert!(list.tab(true));
        assert_eq!(list.text, "• Item");
    }

    #[test]
    fn word_navigation_and_deletion_work_like_word() {
        let mut d = draft("one two three", "one two three".len());
        d.word_left();
        assert_eq!(d.cursor, 8);
        d.word_left();
        assert_eq!(d.cursor, 4);
        d.word_right();
        assert_eq!(d.cursor, 8);
        assert!(d.delete_word_left());
        assert_eq!(d.text, "one three");
        assert_eq!(d.cursor, 4);
        assert!(d.delete_word_right());
        assert_eq!(d.text, "one ");
        assert_eq!(d.cursor, 4);

        // Ctrl+Home / Ctrl+End and Shift-extend word selection.
        let mut s = draft("alpha beta gamma", 6);
        s.extend(Draft::word_right);
        assert_eq!(s.selected_text(), Some("beta "));
        s.home_paragraph();
        assert_eq!(s.cursor, 0);
        s.end_paragraph();
        assert_eq!(s.cursor, s.text.len());
    }

    #[test]
    fn pending_format_applies_to_next_typed_chars_and_clears_on_cursor_move() {
        let mut d = Draft::new("hello ".into(), vec![plain(12.0)]);
        d.cursor = d.text.len();
        assert_eq!(
            d.format_or_pending(&FormatChange::Bold),
            FormatOutcome::ChangedPending
        );
        assert_eq!(
            d.format_or_pending(&FormatChange::Underline),
            FormatOutcome::ChangedPending
        );
        assert_eq!(
            d.format_or_pending(&FormatChange::Color([1.0, 0.0, 0.0])),
            FormatOutcome::ChangedPending
        );
        assert_eq!(
            d.format_or_pending(&FormatChange::FontSize(16.0)),
            FormatOutcome::ChangedPending
        );
        let active = d.active_style();
        assert!(active.bold && active.underline && (active.size - 16.0).abs() < 0.01);
        d.insert("world");
        let ranges = d.ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].range, 6..11);
        assert_eq!(ranges[0].bold, Some(true));
        assert_eq!(ranges[0].underline, Some(true));
        assert_eq!(ranges[0].color, Some([1.0, 0.0, 0.0]));
        assert_eq!(ranges[0].size, Some(16.0));

        // Setting pending and then moving cursor clears pending without affecting text.
        assert_eq!(
            d.format_or_pending(&FormatChange::Italic),
            FormatOutcome::ChangedPending
        );
        assert!(d.pending.is_some());
        d.left();
        assert!(d.pending.is_none());
    }

    #[test]
    fn bold_switched_on_and_off_while_typing_leaves_the_letters_after_it_plain() {
        let mut d = Draft::new(String::new(), vec![plain(12.0)]);
        d.insert("A ");
        d.format_or_pending(&FormatChange::Bold);
        d.insert("B ");
        assert!(d.active_style().bold);
        d.format_or_pending(&FormatChange::Bold);
        assert!(!d.active_style().bold);
        d.insert("C ");
        let bold: Vec<bool> = d.formats.iter().map(|f| f.bold).collect();
        assert_eq!(bold, [false, false, true, true, false, false]);
        let ranges = d.ranges();
        assert!(ranges.iter().all(|r| r.range.end <= 4));
        // Once the engine holds this, only what is typed next differs from it (without the
        // rebase the bold "B " would still count as a change and C would stay bold).
        d.rebase_looks();
        assert!(d.ranges().is_empty());
        d.format_or_pending(&FormatChange::Bold);
        d.insert("D");
        let ranges = d.ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!(
            (ranges[0].range.clone(), ranges[0].bold),
            (6..7, Some(true))
        );
    }

    #[test]
    fn rich_copy_paste_round_trip_preserves_formatting_and_newlines() {
        let mut src = Draft::new("Bold\nItalic".into(), vec![plain(12.0)]);
        src.anchor = Some(0);
        src.cursor = 4;
        assert!(src.format(FormatChange::Bold));
        src.anchor = Some(5);
        src.cursor = 11;
        assert!(src.format(FormatChange::Italic));
        src.select_all();
        let copied_text = src.selected_text().unwrap().to_owned();
        let copied_formats = src.selected_formats().unwrap();
        assert_eq!(copied_text, "Bold\nItalic");

        let mut dst = Draft::new("Start ".into(), vec![plain(12.0)]);
        dst.cursor = dst.text.len();
        dst.insert_formatted(&copied_text, &copied_formats);
        assert_eq!(dst.text, "Start Bold\nItalic");
        let ranges = dst.ranges();
        assert_eq!(ranges.len(), 2);
        assert_eq!(
            (ranges[0].range.clone(), ranges[0].bold),
            (6..10, Some(true))
        );
        assert_eq!(
            (ranges[1].range.clone(), ranges[1].italic),
            (11..17, Some(true))
        );
    }

    #[test]
    fn toggle_bullet_and_numbered_list_on_multiline_selection() {
        let mut d = draft("One\nTwo\nThree", 0);
        d.select_all();
        assert!(d.format(FormatChange::ToggleBulletList));
        assert_eq!(d.text, "• One\n• Two\n• Three");
        assert!(d.format(FormatChange::ToggleNumberedList));
        assert_eq!(d.text, "1. One\n2. Two\n3. Three");
        assert!(d.format(FormatChange::ToggleNumberedList));
        assert_eq!(d.text, "One\nTwo\nThree");
    }

    #[test]
    fn cursor_and_vertical_movement_handle_empty_newline_lines() {
        let letters = page(&["abc", "def"]);
        let d_base = draft("abc\n\ndef", 0);
        let p = Placement::find(&letters, &d_base, 0.0).unwrap();
        // Cursor on the blank line (index 4, between the two '\n's) sits one line step below "abc".
        let blank = draft("abc\n\ndef", 4);
        assert_eq!(p.cursor(&blank), Some((0.0, 20.0, 32.0)));
        // Cursor at trailing newline sits one line step below the last line.
        let trailing = draft("abc\ndef\n", 8);
        assert_eq!(p.cursor(&trailing), Some((0.0, 40.0, 52.0)));
        // Down from "abc" lands on blank line (4), Down again lands on "def" (5).
        let mut nav = draft("abc\n\ndef", 0);
        p.vertical(&mut nav, 1, None);
        assert_eq!(nav.cursor, 4);
        p.vertical(&mut nav, 1, None);
        assert_eq!(nav.cursor, 5);
        p.vertical(&mut nav, -1, None);
        assert_eq!(nav.cursor, 4);
        p.vertical(&mut nav, -1, None);
        assert_eq!(nav.cursor, 0);
    }

    #[test]
    fn a_sealed_step_is_not_indented_twice_and_justify_works_again() {
        use pdfcraft_engine::TextAlign;

        let mut d = Draft::new("Some words".into(), vec![plain(12.0)]);
        d.shown_align = Some(TextAlign::Justify);
        d.format_or_pending(&FormatChange::Indent);
        d.format_or_pending(&FormatChange::Align(TextAlign::Left));
        d.rebase_paragraph();
        d.format_or_pending(&FormatChange::Indent);
        assert_eq!(d.indent, Some(INDENT_STEP_PT));
        assert_eq!(
            d.format_or_pending(&FormatChange::Align(TextAlign::Justify)),
            FormatOutcome::ChangedText
        );
        assert_eq!(d.align, Some(TextAlign::Justify));
    }

    #[test]
    fn clear_formatting_takes_the_four_looks_off() {
        let mut d = Draft::new("Hello".into(), vec![plain(14.0)]);
        d.select_all();
        for change in [
            FormatChange::Bold,
            FormatChange::Italic,
            FormatChange::Underline,
            FormatChange::Strikethrough,
        ] {
            d.format_or_pending(&change);
        }
        d.format_or_pending(&FormatChange::ClearFormatting);
        let style = d.active_style();
        assert!(!style.bold && !style.italic && !style.underline && !style.strikethrough);
        assert_eq!(style.size, 14.0);
        assert!(d.ranges().is_empty());
    }

    #[test]
    fn strikethrough_super_subscript_render_mode_and_paragraph_spacing() {
        use pdfcraft_engine::{TextRenderMode, TextScript};

        let mut d = Draft::new("Hello H2O E=mc2".into(), vec![plain(12.0)]);
        // Strikethrough on "Hello"
        d.anchor = Some(0);
        d.cursor = 5;
        assert!(d.format(FormatChange::Strikethrough));
        assert!(d.active_style().strikethrough);
        let ranges = d.ranges();
        assert_eq!(ranges[0].range, 0..5);
        assert_eq!(ranges[0].strikethrough, Some(true));
        // Toggle off
        assert!(d.format(FormatChange::Strikethrough));
        assert!(!d.active_style().strikethrough);

        // Subscript on "2" in H2O
        d.anchor = Some(7);
        d.cursor = 8;
        assert!(d.format(FormatChange::Subscript));
        assert_eq!(d.active_style().script, TextScript::Subscript);
        // Superscript on "2" in E=mc2
        d.anchor = Some(14);
        d.cursor = 15;
        assert!(d.format(FormatChange::Superscript));
        assert_eq!(d.active_style().script, TextScript::Superscript);

        // Render mode + stroke color & width on "Hello"
        d.anchor = Some(0);
        d.cursor = 5;
        assert!(d.format(FormatChange::RenderMode(TextRenderMode::FillStroke)));
        assert!(d.format(FormatChange::StrokeColor([0.8, 0.1, 0.2])));
        assert!(d.format(FormatChange::StrokeWidth(1.25)));
        let active = d.active_style();
        assert_eq!(active.render_mode, TextRenderMode::FillStroke);
        assert_eq!(active.stroke_color, [0.8, 0.1, 0.2]);
        assert!((active.stroke_width - 1.25).abs() < 1e-6);

        let ranges = d.ranges();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].render_mode, Some(TextRenderMode::FillStroke));
        assert_eq!(ranges[0].stroke_color, Some([0.8, 0.1, 0.2]));
        assert_eq!(ranges[0].stroke_width, Some(1.25));
        assert_eq!(ranges[1].script, Some(TextScript::Subscript));
        assert_eq!(ranges[2].script, Some(TextScript::Superscript));

        // Paragraph-level indent, outdent, word spacing, space_after
        assert!(d.format(FormatChange::Indent));
        assert_eq!(d.indent, Some(INDENT_STEP_PT));
        assert!(d.format(FormatChange::Indent));
        assert_eq!(d.indent, Some(INDENT_STEP_PT * 2.0));
        assert!(d.format(FormatChange::Outdent));
        assert_eq!(d.indent, Some(INDENT_STEP_PT));
        assert!(d.format(FormatChange::WordSpacing(2.5)));
        assert_eq!(d.word_spacing, Some(2.5));
        assert!(d.format(FormatChange::SpaceAfter(10.0)));
        assert_eq!(d.space_after, Some(10.0));
        assert!(d.has_block_style_changes());
    }

    #[test]
    fn copied_formatting_gives_the_selection_every_look_and_leaves_its_font_alone() {
        let mut d = Draft::new("one two".into(), vec![Format::default(); 7]);
        d.put_caret(7, Some(4));
        let paint = Paint {
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            color: [1.0, 0.0, 0.0],
            size: 20.0,
            family: None,
            resource: None,
        };
        assert!(d.format(FormatChange::Paint(Box::new(paint.clone()))));
        let after = d.char_formats();
        assert_eq!(after[0], Format::default(), "outside the selection");
        let want = Format {
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            color: [1.0, 0.0, 0.0],
            size: 20.0,
            ..Format::default()
        };
        assert!(after[4..].iter().all(|f| *f == want));
        let paint = Paint {
            resource: Some("F2".into()),
            ..paint
        };
        assert!(d.format(FormatChange::Paint(Box::new(paint))));
        assert_eq!(d.char_formats()[5].resource.as_deref(), Some("F2"));
    }
}
