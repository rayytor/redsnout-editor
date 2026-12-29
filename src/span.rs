//! A selection that runs across paragraphs: from a place in one paragraph to a place in
//! another, on the same page or a later one, with the paragraphs between them.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::editing::{
    ActiveStyle, Draft, Format, FormatChange, FormatToggles, Letter, ParagraphFormat, Placement,
    StyleRange, Vertical, letter_start,
};

/// How far the point is from the box `b` (0 on it).
fn away(b: [f64; 4], x: f64, y: f64) -> f64 {
    let dx = (b[0] - x).max(x - b[2]).max(0.0);
    let dy = (b[1] - y).max(y - b[3]).max(0.0);
    dx.hypot(dy)
}

/// The paragraph (of those with these `boxes`) that a click beside the text means, and how far
/// the nearest one is. The nearest straight above, below or beside the click, else the nearest
/// of all, tells the column; of the paragraphs in it the one nearest in height is meant: right
/// of a short title, the title and not the wide paragraph under it.
pub fn nearest_box(boxes: &[[f64; 4]], x: f64, y: f64) -> Option<(usize, f64)> {
    let nearest = |of: &mut dyn Iterator<Item = usize>| {
        of.min_by(|&a, &b| away(boxes[a], x, y).total_cmp(&away(boxes[b], x, y)))
    };
    let straight = |&i: &usize| {
        let b = boxes[i];
        (x >= b[0] && x <= b[2]) || (y >= b[1] && y <= b[3])
    };
    let near = nearest(&mut (0..boxes.len()).filter(straight))
        .or_else(|| nearest(&mut (0..boxes.len())))?;
    let column = boxes[near];
    let height = |i: usize| (boxes[i][1] - y).max(y - boxes[i][3]).max(0.0);
    let meant = (0..boxes.len())
        .filter(|&i| boxes[i][0] < column[2] && boxes[i][2] > column[0])
        .min_by(|&a, &b| {
            let side = || away(boxes[a], x, y).total_cmp(&away(boxes[b], x, y));
            height(a).total_cmp(&height(b)).then_with(side)
        });
    Some((meant.unwrap_or(near), away(column, x, y)))
}

/// A paragraph that the selection can run through.
pub struct Part {
    pub page: usize,
    /// Its number among its page's paragraphs, as the engine counts them.
    pub block: usize,
    /// Its text and looks (the cursor and selection in it are not used).
    pub draft: Draft,
    /// The family of the paragraph's font, as the file names it.
    pub family: String,
    /// The paragraph's box on its page, in points (y down).
    bounds: [f64; 4],
    /// Where its letters are on the page, once the page's letters are known.
    placement: Option<Placement>,
}

impl Part {
    pub fn new(page: usize, block: usize, draft: Draft, family: String, bounds: [f64; 4]) -> Self {
        let bounds = [
            bounds[0].min(bounds[2]),
            bounds[1].min(bounds[3]),
            bounds[0].max(bounds[2]),
            bounds[1].max(bounds[3]),
        ];
        Self {
            page,
            block,
            draft,
            family,
            bounds,
            placement: None,
        }
    }

    /// How far the point is from the paragraph's box (0 on it).
    fn distance(&self, x: f64, y: f64) -> f64 {
        away(self.bounds, x, y)
    }

    /// The paragraph's box on its page: left, top, right, bottom in points.
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    fn height(&self) -> f64 {
        self.bounds[3] - self.bounds[1]
    }

    /// Whether the two lie in the same stretch of the page's width.
    fn shares_width(&self, other: &Self) -> bool {
        self.bounds[0] < other.bounds[2] && self.bounds[2] > other.bounds[0]
    }
}

/// The paragraphs of one page, `parts` in the order the engine numbers them, with each one right
/// after the one directly above it in its column, where the engine numbers that one later: it
/// goes by the order a file draws in, and a textbook draws its large headings after the text
/// under them. Backspace at the start of that text joined it to the heading at the top of the page.
fn column_order(parts: Vec<Part>) -> Vec<Part> {
    // The paragraph directly above `j` (y down) in the same stretch of the page's width. The box of
    // a large heading reaches into that of the text under it.
    let above = |j: usize| {
        let b = parts[j].bounds;
        (0..parts.len())
            .filter(|i| {
                let a = parts[*i].bounds;
                let reach = parts[*i].height().min(parts[j].height()) / 2.0;
                *i != j && parts[*i].shares_width(&parts[j]) && a[1] < b[1] && a[3] <= b[1] + reach
            })
            .max_by(|i, k| parts[*i].bounds[3].total_cmp(&parts[*k].bounds[3]))
    };
    let mut order: Vec<usize> = Vec::with_capacity(parts.len());
    let mut placed = vec![false; parts.len()];
    for j in 0..parts.len() {
        // `j`, and the ones numbered after it that stand over it, from the bottom up.
        let mut run = Vec::new();
        let mut at = Some(j).filter(|j| !placed[*j]);
        while let Some(i) = at {
            placed[i] = true;
            run.push(i);
            at = above(i).filter(|a| !placed[*a]);
        }
        order.extend(run.into_iter().rev());
    }
    let mut parts: Vec<Option<Part>> = parts.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| parts[i].take()).collect()
}

/// A place in the text: a paragraph and a byte offset in its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub page: usize,
    pub block: usize,
    pub at: usize,
}

/// A paragraph whose looks change: its text (unchanged) and the looks that differ from its own.
pub struct Restyled {
    pub page: usize,
    pub block: usize,
    pub text: String,
    pub ranges: Vec<StyleRange>,
    pub paragraph: ParagraphFormat,
}

/// What removing the selected text does to the page's paragraphs.
pub struct Removal {
    /// The paragraphs that go: each one's page and number.
    pub emptied: Vec<(usize, usize)>,
    /// The paragraph that stays, if any.
    pub kept: Option<Kept>,
}

/// The paragraph the selection starts in, after the selected text is removed: what is left of
/// it, followed by what is left of the paragraph the selection ends in.
pub struct Kept {
    pub page: usize,
    pub block: usize,
    /// Its text before.
    pub original: String,
    /// Its text now, with the cursor where the selection was.
    pub draft: Draft,
    /// Its top on the page, in points.
    pub top: f64,
}

/// A step of the selection's end, from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// A jump of the selection's end (Ctrl and a key).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// The start of the whole text.
    Start,
    /// The end of the whole text.
    End,
    /// The start of the paragraph the end is in, or of the one before when it is there already.
    PreviousParagraph,
    /// The start of the next paragraph.
    NextParagraph,
}

/// A place in the text as the selection counts: a paragraph of its list and a byte offset.
type At = (usize, usize);
/// The selection's two ends in reading order, and the paragraphs selected whole besides.
type Extent = (At, At, Vec<usize>);

/// The longest text that counts as an item's number or bullet in the margin ("12.", "(a)").
const MARKER_CHARS: usize = 4;

/// The selection: it starts at `anchor` and ends at `head`.
pub struct Span {
    /// The paragraphs of the pages looked at so far, page by page, each page's from the top
    /// down (side by side: left first).
    parts: Vec<Part>,
    /// The pages whose paragraphs are in `parts`.
    pages: BTreeSet<usize>,
    /// The pages whose letters are known.
    lettered: BTreeSet<usize>,
    anchor: Place,
    head: Place,
    /// Everything from the start to the end is selected, also what lies beside (Select All).
    all: bool,
    /// The point of the page the selection was started at, on no paragraph, until that page's
    /// letters are known: it then starts at the letter nearest the point.
    anchor_point: Option<(f64, f64)>,
}

impl Span {
    /// An empty selection at `anchor`, in one of `parts`, the paragraphs of its page. `None`
    /// when that paragraph is not among them.
    pub fn new(parts: Vec<Part>, anchor: Place) -> Option<Self> {
        let mut span = Self {
            parts: Vec::new(),
            pages: BTreeSet::new(),
            lettered: BTreeSet::new(),
            anchor,
            head: anchor,
            all: false,
            anchor_point: None,
        };
        span.add_page(anchor.page, parts);
        span.index(anchor).map(|_| span)
    }

    /// An empty selection at the text nearest the point (x, y) of `page`, which need not be on
    /// a paragraph (a drag that starts on the blank part of a page). `parts` are the page's
    /// paragraphs; `None` when it has none.
    pub fn from_point(page: usize, parts: Vec<Part>, x: f64, y: f64) -> Option<Self> {
        let start = Place {
            page,
            block: 0,
            at: 0,
        };
        let mut span = Self {
            parts: Vec::new(),
            pages: BTreeSet::new(),
            lettered: BTreeSet::new(),
            anchor: start,
            head: start,
            all: false,
            anchor_point: Some((x, y)),
        };
        span.add_page(page, parts);
        let place = span.place(page, x, y)?;
        span.anchor = place;
        span.head = place;
        Some(span)
    }

    /// All the text of a page: `parts` are its paragraphs. `None` when it has none.
    pub fn all(page: usize, parts: Vec<Part>) -> Option<Self> {
        let mut span = Self {
            parts: Vec::new(),
            pages: BTreeSet::new(),
            lettered: BTreeSet::new(),
            anchor: Place {
                page,
                block: 0,
                at: 0,
            },
            head: Place {
                page,
                block: 0,
                at: 0,
            },
            all: true,
            anchor_point: None,
        };
        span.add_page(page, parts);
        let (first, last) = (span.parts.first()?, span.parts.last()?);
        span.anchor = Place {
            page,
            block: first.block,
            at: 0,
        };
        span.head = Place {
            page,
            block: last.block,
            at: last.draft.text.len(),
        };
        Some(span)
    }

    /// Selects all the text of the pages given so far, from the first paragraph's start to the
    /// last one's end.
    pub fn select_given(&mut self) {
        let (Some(first), Some(last)) = (self.parts.first(), self.parts.last()) else {
            return;
        };
        self.anchor = Place {
            page: first.page,
            block: first.block,
            at: 0,
        };
        self.head = Place {
            page: last.page,
            block: last.block,
            at: last.draft.text.len(),
        };
        self.all = true;
    }

    /// Whether the paragraphs of `page` were given.
    pub fn has_page(&self, page: usize) -> bool {
        self.pages.contains(&page)
    }

    /// Whether `page` has paragraphs among those given.
    pub fn has_parts_on(&self, page: usize) -> bool {
        self.parts.iter().any(|p| p.page == page)
    }

    /// Gives the paragraphs of `page`. Given again (after their looks changed), they take the
    /// place of the old ones, and the page's letters are no longer known.
    pub fn add_page(&mut self, page: usize, parts: Vec<Part>) {
        if self.pages.contains(&page) {
            let old: Vec<Part> = {
                let (old, rest) = std::mem::take(&mut self.parts)
                    .into_iter()
                    .partition(|p| p.page == page);
                self.parts = rest;
                old
            };
            self.lettered.remove(&page);
            self.parts.extend(parts.into_iter().map(|mut part| {
                // Until the new letters come, the old ones show roughly where the text is.
                part.placement = old
                    .iter()
                    .find(|o| o.block == part.block && o.draft.text == part.draft.text)
                    .and_then(|o| o.placement.clone());
                part
            }));
        } else {
            self.parts.extend(parts);
        }
        self.pages.insert(page);
        // The engine numbers a page's paragraphs in reading order (a left column before the
        // right one), which a sort by place on the page would lose.
        self.parts.sort_by_key(|p| p.page);
        let range = self.page_slice(page);
        let mut slice: Vec<Part> = self.parts.drain(range.clone()).collect();
        slice.sort_by_key(|p| p.block);
        self.parts
            .splice(range.start..range.start, column_order(slice));
        self.clamp_places();
    }

    /// Keeps the selection's two ends inside the text they stand in: after a paragraph was
    /// given again with another text (it was re-wrapped, or text moved to the next page), an
    /// offset made for the old text may lie past the new one's end or inside a letter.
    fn clamp_places(&mut self) {
        for place in [&mut self.anchor, &mut self.head] {
            let Some(part) = self
                .parts
                .iter()
                .find(|p| p.page == place.page && p.block == place.block)
            else {
                continue;
            };
            let text = &part.draft.text;
            let mut at = place.at.min(text.len());
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            place.at = at;
        }
    }

    /// The pages whose paragraphs the selection holds.
    pub fn pages(&self) -> Vec<usize> {
        self.pages.iter().copied().collect()
    }

    /// The letters of `page` (its text layer): its paragraphs are looked for among them.
    pub fn set_letters(&mut self, page: usize, letters: &[Letter]) {
        for part in self.parts.iter_mut().filter(|p| p.page == page) {
            part.placement = Placement::find_across(
                letters,
                &part.draft,
                Some((part.bounds[0], part.bounds[2])),
                part.bounds[1],
            );
        }
        self.lettered.insert(page);
        // A selection started beside the text starts at the letter nearest that point.
        if page == self.anchor.page
            && let Some((x, y)) = self.anchor_point.take()
            && let Some(place) = self.place(page, x, y)
        {
            if self.head == self.anchor {
                self.head = place;
            }
            self.anchor = place;
        }
    }

    /// The pages whose letters are needed and not known: those the selection starts and ends
    /// on.
    pub fn needs_letters(&self) -> Vec<usize> {
        let mut pages = vec![self.anchor.page];
        if self.head.page != self.anchor.page {
            pages.push(self.head.page);
        }
        pages.retain(|p| !self.lettered.contains(p));
        pages
    }

    /// Whether the letters of `page` are known.
    pub fn has_letters(&self, page: usize) -> bool {
        self.lettered.contains(&page)
    }

    /// The pages whose paragraphs were given, the first and the last.
    pub fn page_range(&self) -> (usize, usize) {
        (
            self.pages.first().copied().unwrap_or(self.anchor.page),
            self.pages.last().copied().unwrap_or(self.anchor.page),
        )
    }

    pub fn head(&self) -> Place {
        self.head
    }

    /// The paragraphs selected (each a page and a paragraph of it), in reading order.
    pub fn selected_blocks(&self) -> Vec<(usize, usize)> {
        self.ranges()
            .into_iter()
            .map(|(i, _)| (self.parts[i].page, self.parts[i].block))
            .collect()
    }

    /// Where the selection starts.
    pub fn anchor(&self) -> Place {
        self.anchor
    }

    /// Everything is selected (Select All).
    pub fn is_all(&self) -> bool {
        self.all
    }

    /// Whether `place` is a place in one of the paragraphs given: its paragraph is there and
    /// the offset is within its text, between two letters.
    pub fn holds(&self, place: Place) -> bool {
        self.index(place)
            .is_some_and(|i| self.parts[i].draft.text.is_char_boundary(place.at))
    }

    /// The selection ends at byte `at` of the paragraph it starts in.
    pub fn head_at(&mut self, at: usize) {
        self.head = Place { at, ..self.anchor };
    }

    /// Nothing is selected any more: the selection starts where it ends.
    pub fn collapse_head(&mut self) {
        self.anchor = self.head;
    }

    /// The selection ends at `place`.
    pub fn head_to(&mut self, place: Place) {
        self.head = place;
    }

    /// Where the selection's end is on its page, as a box in points: the cursor's place when
    /// the page's letters are known, or else its paragraph.
    pub fn head_box(&self) -> Option<[f64; 4]> {
        let part = &self.parts[self.index(self.head)?];
        let mut draft = part.draft.clone();
        draft.anchor = None;
        draft.cursor = letter_start(&draft.text, self.head.at);
        let cursor = part.placement.as_ref().and_then(|p| p.cursor(&draft));
        Some(match cursor {
            Some((x, top, bottom)) => [x, top, x, bottom],
            None => part.bounds,
        })
    }

    /// Where `place`'s paragraph is in `parts`.
    fn index(&self, place: Place) -> Option<usize> {
        self.parts
            .iter()
            .position(|p| p.page == place.page && p.block == place.block)
    }

    /// Whether the point (points, y down) of `page` is on one of its paragraphs.
    pub fn on_part(&self, page: usize, x: f64, y: f64) -> bool {
        self.parts
            .iter()
            .filter(|p| p.page == page)
            .any(|p| p.distance(x, y) <= p.height().min(12.0) / 2.0)
    }

    /// The paragraph of `page` nearest the point, and the place in its text nearest the point.
    fn place(&self, page: usize, x: f64, y: f64) -> Option<Place> {
        let part = self
            .parts
            .iter()
            .filter(|p| p.page == page)
            .min_by(|a, b| a.distance(x, y).total_cmp(&b.distance(x, y)))?;
        let at = match &part.placement {
            Some(p) => p.offset_near(&part.draft, x, y)?,
            // Its letters were not found on the page: its start or its end.
            None if y < (part.bounds[1] + part.bounds[3]) / 2.0 => 0,
            None => part.draft.text.len(),
        };
        Some(Place {
            page,
            block: part.block,
            at,
        })
    }

    /// The selection now ends at the point (x, y) of `page`, whose paragraphs were given. Gives
    /// `false`, and changes nothing, while that page's letters are not known.
    pub fn point_to(&mut self, page: usize, x: f64, y: f64) -> bool {
        if !self.lettered.contains(&page) {
            return false;
        }
        if let Some(head) = self.place(page, x, y) {
            self.head = head;
            self.all = false;
        }
        true
    }

    /// The paragraph that is the number or bullet of paragraph `i`: a short text close by on
    /// its left, level with its first row.
    fn marker_of(&self, i: usize) -> Option<usize> {
        let part = &self.parts[i];
        self.page_slice(part.page)
            .filter(|&m| {
                let mark = &self.parts[m];
                let text = mark.draft.text.trim();
                let h = mark.height();
                m != i
                    && !text.is_empty()
                    && text.chars().count() <= MARKER_CHARS
                    && mark.bounds[2] <= part.bounds[0] + 1.0
                    && part.bounds[0] - mark.bounds[2] < 3.0 * h
                    && (mark.bounds[1] - part.bounds[1]).abs() < 0.75 * h
            })
            .min_by(|&a, &b| {
                self.parts[a].bounds[2]
                    .total_cmp(&self.parts[b].bounds[2])
                    .reverse()
            })
    }

    /// The number or bullet of the paragraph the selection's end is in, when that is a paragraph
    /// of its own beside it: its page and its number among the page's paragraphs.
    pub fn head_marker(&self) -> Option<(usize, usize)> {
        let m = self.marker_of(self.index(self.head)?)?;
        Some((self.parts[m].page, self.parts[m].block))
    }

    /// The places in `parts` of the paragraphs of `page` (they are in order of page).
    fn page_slice(&self, page: usize) -> Range<usize> {
        let start = self.parts.partition_point(|p| p.page < page);
        let end = self.parts.partition_point(|p| p.page <= page);
        start..end
    }

    /// Whether paragraph `m` is some paragraph's number or bullet.
    fn is_marker(&self, m: usize) -> bool {
        self.page_slice(self.parts[m].page)
            .any(|i| self.marker_of(i) == Some(m))
    }

    /// The selection's two ends in reading order (each a paragraph of `parts` and an offset),
    /// and the paragraphs selected whole besides: those between the two that lie in the same
    /// stretch of the page's width as they do, and the number or bullet of every selected
    /// paragraph but the first (that one stays a paragraph, and keeps its number). `None` when
    /// nothing is selected.
    fn extent(&self) -> Option<Extent> {
        let a = (self.index(self.anchor)?, self.anchor.at);
        let h = (self.index(self.head)?, self.head.at);
        if a == h {
            return None;
        }
        let (first, last) = if a <= h { (a, h) } else { (h, a) };
        if first.0 == last.0 {
            return Some((first, last, Vec::new()));
        }
        let (fb, lb) = (self.parts[first.0].bounds, self.parts[last.0].bounds);
        let (left, right) = (fb[0].min(lb[0]), fb[2].max(lb[2]));
        let mut whole: Vec<usize> = (first.0 + 1..last.0)
            .filter(|&i| {
                let b = self.parts[i].bounds;
                self.all || (b[0] < right && b[2] > left)
            })
            .collect();
        let markers: Vec<usize> = whole
            .iter()
            .copied()
            .chain([last.0])
            .filter_map(|i| self.marker_of(i))
            .filter(|m| *m != first.0 && *m != last.0 && whole.binary_search(m).is_err())
            .collect();
        whole.extend(markers);
        whole.sort_unstable();
        whole.dedup();
        Some((first, last, whole))
    }

    /// The selected bytes of each paragraph that has any, in reading order.
    fn ranges(&self) -> Vec<(usize, Range<usize>)> {
        let Some((first, last, whole)) = self.extent() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if first.0 == last.0 {
            out.push((first.0, first.1..last.1));
        } else {
            out.push((first.0, first.1..self.parts[first.0].draft.text.len()));
            out.push((last.0, 0..last.1));
            out.extend(
                whole
                    .into_iter()
                    .map(|i| (i, 0..self.parts[i].draft.text.len())),
            );
        }
        // Never a range that is not inside its paragraph's text.
        for (i, range) in &mut out {
            let text = &self.parts[*i].draft.text;
            let end = range.end.min(text.len());
            range.start = range.start.min(end);
            range.end = end;
        }
        out.retain(|(_, range)| !range.is_empty());
        out.sort_by_key(|(i, _)| *i);
        out
    }

    /// Whether nothing is selected: the selection ends where it starts.
    pub fn is_empty(&self) -> bool {
        self.extent().is_none()
    }

    /// The selected text, a line for each paragraph (a number or bullet on its item's line).
    #[cfg(test)]
    pub fn text(&self) -> String {
        let ranges = self.ranges();
        let mut text = String::new();
        for (n, (i, range)) in ranges.iter().enumerate() {
            text.push_str(&self.parts[*i].draft.text[range.clone()]);
            if let Some((next, _)) = ranges.get(n + 1) {
                let marker = self.marker_of(*next) == Some(*i);
                text.push(if marker { ' ' } else { '\n' });
            }
        }
        text
    }

    /// Boxes to highlight on `page`, in points. Where the selection runs on past a paragraph's
    /// end, the highlight of its last row is a little longer (the paragraph's end is selected
    /// too).
    pub fn boxes(&self, page: usize) -> Vec<[f64; 4]> {
        self.boxes_marking(page, true)
    }

    /// [`Self::boxes`] of the letters alone, without the mark of a paragraph's selected end:
    /// what a link is put over.
    pub fn text_boxes(&self, page: usize) -> Vec<[f64; 4]> {
        self.boxes_marking(page, false)
    }

    fn boxes_marking(&self, page: usize, ends: bool) -> Vec<[f64; 4]> {
        let Some((first, last, whole)) = self.extent() else {
            return Vec::new();
        };
        let mut indices = vec![first.0];
        if last.0 != first.0 {
            indices.push(last.0);
            indices.extend(whole);
        }
        let mut out = Vec::new();
        for i in indices {
            let part = &self.parts[i];
            if part.page != page {
                continue;
            }
            let len = part.draft.text.len();
            let range = if first.0 == last.0 {
                first.1..last.1
            } else if i == first.0 {
                first.1..len
            } else if i == last.0 {
                0..last.1
            } else {
                0..len
            };
            let runs_on = ends && i != last.0;
            match &part.placement {
                Some(p) => {
                    let mut boxes = p.boxes(&part.draft, range.clone());
                    if runs_on {
                        match boxes.last_mut() {
                            Some(b) => b[2] += (b[3] - b[1]) * 0.3,
                            // Nothing of it is selected but its end.
                            None => {
                                let mut end = part.draft.clone();
                                end.anchor = None;
                                end.cursor = len;
                                if let Some((x, top, bottom)) = p.cursor(&end) {
                                    boxes.push([x, top, x + (bottom - top) * 0.3, bottom]);
                                }
                            }
                        }
                    }
                    out.extend(boxes);
                }
                // Its letters are not known (yet): its box, when all of it is selected.
                None if range == (0..len) => out.push(part.bounds),
                None => {}
            }
        }
        out
    }

    /// The selected text and its per-character formats, for rich copy/paste across paragraphs.
    pub fn rich_text(&self) -> (String, Vec<Format>) {
        let ranges = self.ranges();
        let mut text = String::new();
        let mut formats = Vec::new();
        for (n, (i, range)) in ranges.iter().enumerate() {
            let part = &self.parts[*i];
            let slice = &part.draft.text[range.clone()];
            let from = part.draft.text[..range.start].chars().count();
            let count = slice.chars().count();
            text.push_str(slice);
            let slice_fmts = &part.draft.char_formats()[from..from + count];
            formats.extend_from_slice(slice_fmts);
            if let Some((next, _)) = ranges.get(n + 1) {
                let marker = self.marker_of(*next) == Some(*i);
                text.push(if marker { ' ' } else { '\n' });
                formats.push(slice_fmts.last().cloned().unwrap_or_default());
            }
        }
        (text, formats)
    }

    /// Whether all of the selected text is bold, and whether all of it is italic; `None` when
    /// no text is selected.
    #[cfg(test)]
    pub fn style(&self) -> Option<(bool, bool)> {
        let formats: Vec<_> = self
            .ranges()
            .into_iter()
            .flat_map(|(i, range)| self.parts[i].draft.formats_in(range))
            .collect();
        (!formats.is_empty()).then(|| {
            (
                formats.iter().all(|f| f.bold),
                formats.iter().all(|f| f.italic),
            )
        })
    }

    /// The family of the selected paragraphs' font; `None` when they differ.
    pub fn family(&self) -> Option<&str> {
        let ranges = self.ranges();
        let first = &self.parts[ranges.first()?.0].family;
        ranges
            .iter()
            .all(|(i, _)| self.parts[*i].family == *first)
            .then_some(first)
    }

    /// Complete active style across the selected paragraphs; `None` when nothing is selected.
    pub fn active_style(&self) -> Option<ActiveStyle> {
        let formats: Vec<_> = self
            .ranges()
            .into_iter()
            .flat_map(|(i, range)| self.parts[i].draft.formats_in(range))
            .collect();
        let first = formats.first()?;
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
        // The list buttons light when all the selected paragraphs are items of that kind: they
        // lit for none of a list's items. (The alignment is the page's: see
        // `PageView::active_style`.)
        let chosen: Vec<usize> = self.ranges().into_iter().map(|(i, _)| i).collect();
        let items: Vec<Option<bool>> = chosen
            .iter()
            .filter(|i| !self.is_marker(**i))
            .map(|i| self.parts[*i].draft.list_kind())
            .collect();
        let all_items =
            |numbered: bool| !items.is_empty() && items.iter().all(|k| *k == Some(numbered));
        Some(ActiveStyle {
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
            align: None,
            line_spacing: None,
            char_spacing: first.char_spacing,
            word_spacing: 0.0,
            space_after: 0.0,
            indent: 0.0,
            scale: first.scale,
            bullet_list: all_items(false),
            numbered_list: all_items(true),
        })
    }

    /// Changes how the selected text looks. Gives the paragraphs to rewrite.
    pub fn format(&mut self, change: FormatChange) -> Vec<Restyled> {
        if let FormatChange::ToggleBulletList | FormatChange::ToggleNumberedList = change {
            return self.toggle_list(change == FormatChange::ToggleNumberedList);
        }
        let Some(active) = self.active_style() else {
            return Vec::new();
        };
        let toggles = FormatToggles {
            all_bold: active.bold,
            all_italic: active.italic,
            all_underline: active.underline,
            all_strike: active.strikethrough,
            all_super: active.script == pdfcraft_engine::TextScript::Superscript,
            all_sub: active.script == pdfcraft_engine::TextScript::Subscript,
        };
        self.ranges()
            .into_iter()
            .map(|(i, range)| {
                let part = &mut self.parts[i];
                part.draft.format_range_with(range, &change, toggles);
                Restyled {
                    page: part.page,
                    block: part.block,
                    text: part.draft.text.clone(),
                    ranges: part.draft.ranges(),
                    paragraph: part.draft.paragraph_format(),
                }
            })
            .collect()
    }

    /// Makes each selected paragraph an item of a bulleted (or `numbered`) list, the numbers
    /// counting up from 1; when every one of them is one already, takes the markers away.
    fn toggle_list(&mut self, numbered: bool) -> Vec<Restyled> {
        // A number or bullet standing in the margin is no item.
        let which: Vec<usize> = self
            .ranges()
            .into_iter()
            .map(|(i, _)| i)
            .filter(|i| !self.is_marker(*i))
            .collect();
        let all = which
            .iter()
            .all(|i| self.parts[*i].draft.list_kind() == Some(numbered));
        which
            .into_iter()
            .enumerate()
            .map(|(n, i)| {
                let marker = match (all, numbered) {
                    (true, _) => None,
                    (false, true) => Some(format!("{}. ", n + 1)),
                    (false, false) => Some("• ".to_owned()),
                };
                let part = &mut self.parts[i];
                part.draft.set_list_marker(marker.as_deref());
                Restyled {
                    page: part.page,
                    block: part.block,
                    text: part.draft.text.clone(),
                    ranges: part.draft.ranges(),
                    paragraph: part.draft.paragraph_format(),
                }
            })
            .collect()
    }

    /// What removing the selected text, and typing `typed` in its place, does: the paragraph
    /// the selection starts in keeps what is before the selection, then comes `typed`, then
    /// what is after the selection in the paragraph it ends in; the two are one paragraph from
    /// then on. The other selected paragraphs go, and so does the first when nothing is left of
    /// it. `None` when nothing is selected.
    pub fn removal(&self, typed: &str) -> Option<Removal> {
        let (first, last, whole) = self.extent()?;
        let (start, end) = (&self.parts[first.0], &self.parts[last.0]);
        // From the empty row a paragraph ends with to the start of the one below (Backspace
        // there): the row goes and the paragraph below moves up, as a paragraph of its own.
        let blank_row = typed.is_empty()
            && first.0 != last.0
            && whole.is_empty()
            && last.1 == 0
            && first.1 == start.draft.text.len()
            && start.draft.text.ends_with('\n');
        if blank_row {
            let mut draft = start.draft.clone();
            draft.anchor = None;
            draft.cursor = first.1;
            draft.backspace();
            return Some(Removal {
                emptied: Vec::new(),
                kept: Some(Kept {
                    page: start.page,
                    block: start.block,
                    original: start.draft.text.clone(),
                    draft,
                    top: start.bounds[1],
                }),
            });
        }
        let mut draft = start.draft.joined(first.1, &end.draft, last.1);
        draft.insert(typed);
        let mut emptied: Vec<(usize, usize)> = whole
            .into_iter()
            .map(|i| (self.parts[i].page, self.parts[i].block))
            .collect();
        if last.0 != first.0 {
            emptied.push((end.page, end.block));
        }
        let kept = if draft.text.trim().is_empty() {
            emptied.push((start.page, start.block));
            None
        } else {
            Some(Kept {
                page: start.page,
                block: start.block,
                original: start.draft.text.clone(),
                draft,
                top: start.bounds[1],
            })
        };
        Some(Removal { emptied, kept })
    }

    /// The selection's start (`false`) or end (`true`) in reading order.
    pub fn edge(&self, end: bool) -> Place {
        let a = (self.index(self.anchor), self.anchor.at);
        let h = (self.index(self.head), self.head.at);
        if (a <= h) == end {
            self.head
        } else {
            self.anchor
        }
    }

    /// The pages next to the selection's end, which a step of it may go on to: their
    /// paragraphs should be given first.
    pub fn pages_beside_head(&self) -> [Option<usize>; 2] {
        [self.head.page.checked_sub(1), Some(self.head.page + 1)]
    }

    /// Whether the paragraphs of `from` and `to` are next to each other in the text, `to` the
    /// one before `from` (after it, `forward`): taking away what lies between the two takes away
    /// only the break between them, and no paragraph.
    pub fn next_to(&self, from: Place, to: Place, forward: bool) -> bool {
        let (Some(a), Some(b)) = (self.index(from), self.index(to)) else {
            return false;
        };
        let (first, last) = if forward { (a, b) } else { (b, a) };
        first < last && (first + 1..last).all(|i| self.is_marker(i))
    }

    /// Moves the selection's end one step. At a paragraph's edge it goes on into the next
    /// paragraph (or the one before) in the same stretch of the page's width, on the next page
    /// when the page has no more; numbers and bullets in the margin are passed over.
    /// With Up or Down, `goal` is the x a run of presses aims for; the x aimed for is given back.
    pub fn move_head(&mut self, step: Move, goal: Option<f64>) -> Option<f64> {
        let i = self.index(self.head)?;
        self.all = false;
        let part = &self.parts[i];
        let mut draft = part.draft.clone();
        draft.anchor = None;
        draft.cursor = letter_start(&draft.text, self.head.at);
        let before = draft.cursor;
        let len = draft.text.len();
        // Whether the step stayed in the paragraph, and the x an Up or Down aimed for.
        let mut by_line = None;
        match (step, &part.placement) {
            (Move::Left, _) => draft.left(),
            (Move::Right, _) => draft.right(),
            (Move::Up | Move::Down, Some(p)) => {
                let v = p.vertical(&mut draft, if step == Move::Up { -1 } else { 1 }, goal);
                by_line = Some(v);
            }
            (Move::Home, Some(p)) => p.line_edge(&mut draft, false),
            (Move::End, Some(p)) => p.line_edge(&mut draft, true),
            (Move::Up, None) => {
                draft.cursor = 0;
                by_line = Some(Vertical::unplaced(goal));
            }
            (Move::Down, None) => {
                draft.cursor = len;
                by_line = Some(Vertical::unplaced(goal));
            }
            (Move::Home, None) => draft.cursor = 0,
            (Move::End, None) => draft.cursor = len,
        }
        let aimed = by_line.and_then(|v| v.x);
        // A space that ends the paragraph is no step: nothing shows there.
        // A line end that ends it is one: the caret steps onto the empty row after it.
        let past_end = step == Move::Right
            && before >= draft.text.trim_end().len()
            && !draft.text.ends_with('\n');
        let stayed = match by_line {
            Some(v) => v.moved,
            None => draft.cursor != before && !past_end,
        };
        if stayed || matches!(step, Move::Home | Move::End) {
            self.head.at = draft.cursor;
            return aimed;
        }
        let forward = matches!(step, Move::Right | Move::Down);
        let Some(n) = self.neighbour(i, forward) else {
            // The document's first or last line: Up and Down go to the line's edge.
            if by_line.is_some() {
                self.head.at = draft.cursor;
            }
            return aimed;
        };
        let next = &self.parts[n];
        let x = goal.or_else(|| {
            part.placement
                .as_ref()
                .and_then(|p| p.cursor(&draft))
                .map(|(x, _, _)| x)
        });
        let row = |l: &Letter| (l.rect[1] + l.rect[3]) / 2.0;
        let at = match (step, &next.placement, x) {
            (Move::Down, Some(p), Some(x)) => p
                .letters
                .first()
                .and_then(|l| p.offset_near(&next.draft, x, row(l))),
            (Move::Up, Some(p), Some(x)) => p
                .letters
                .last()
                .and_then(|l| p.offset_near(&next.draft, x, row(l))),
            _ => None,
        };
        // Backwards into a paragraph that ends with empty rows (typed ones, read back): onto
        // the last of them, where an empty row is a place to stand.
        let blank_end = !forward && next.draft.text.ends_with('\n');
        let edge = if forward {
            0
        } else if blank_end {
            next.draft.text.len()
        } else {
            next.draft.text.trim_end().len()
        };
        self.head = Place {
            page: next.page,
            block: next.block,
            at: if blank_end { edge } else { at.unwrap_or(edge) },
        };
        aimed.or(x)
    }

    /// Moves the selection's end by a `jump`, over the pages given so far. A line break inside a
    /// paragraph's text ends a paragraph too.
    pub fn jump_head(&mut self, jump: Jump) {
        self.all = false;
        let Some(i) = self.index(self.head) else {
            return;
        };
        let lone = |n: &usize| !self.is_marker(*n);
        let place = |n: usize, at: usize| Place {
            page: self.parts[n].page,
            block: self.parts[n].block,
            at,
        };
        let text = &self.parts[i].draft.text;
        let at = letter_start(text, self.head.at);
        let end_of = |n: usize| self.parts[n].draft.text.trim_end().len();
        let head = match jump {
            Jump::Start => (0..self.parts.len()).find(lone).map(|n| place(n, 0)),
            Jump::End => (0..self.parts.len())
                .rev()
                .find(lone)
                .map(|n| place(n, end_of(n))),
            Jump::NextParagraph => match text[at..].find('\n') {
                Some(k) => Some(place(i, at + k + 1)),
                None => match self.neighbour(i, true) {
                    Some(n) => Some(place(n, 0)),
                    None => Some(place(i, end_of(i))),
                },
            },
            Jump::PreviousParagraph => {
                let start = text[..at].rfind('\n').map_or(0, |k| k + 1);
                if at > start {
                    Some(place(i, start))
                } else if start > 0 {
                    let before = text[..start - 1].rfind('\n').map_or(0, |k| k + 1);
                    Some(place(i, before))
                } else {
                    self.neighbour(i, false).map(|n| {
                        let last = self.parts[n].draft.text.trim_end();
                        place(n, last.rfind('\n').map_or(0, |k| k + 1))
                    })
                }
            }
        };
        if let Some(head) = head {
            self.head = head;
        }
    }

    /// The paragraph after (`forward`) or before paragraph `i` that is no number or bullet: in
    /// the same stretch of the page's width, and where that ends (the foot or the head of a
    /// column) in the next column of the page to the right (or the one before, to the left), and
    /// after the last column, in the first column of the next page (the last column of the one
    /// before).
    fn neighbour(&self, i: usize, forward: bool) -> Option<usize> {
        let me = &self.parts[i];
        // On the same page, below the paragraph (above it, backwards): the engine may number a
        // figure's labels after the text under the figure, and Shift+Down from that text went up
        // to the labels at the top of the page.
        let middle = |b: [f64; 4]| (b[1] + b[3]) / 2.0;
        let onward = |other: &Part| {
            other.page != me.page
                || if forward {
                    middle(other.bounds) > middle(me.bounds)
                } else {
                    middle(other.bounds) < middle(me.bounds)
                }
        };
        let fits = |n: &usize| {
            let other = &self.parts[*n];
            other.shares_width(me) && !self.is_marker(*n) && onward(other)
        };
        let near = if forward {
            (i + 1..self.parts.len()).find(fits)
        } else {
            (0..i).rev().find(fits)
        };
        if let Some(n) = near.filter(|n| self.parts[*n].page == me.page) {
            return Some(self.between(i, Some(n), forward).unwrap_or(n));
        }
        if let Some(n) = self.between(i, None, forward) {
            return Some(n);
        }
        // The next column on the page: the nearest of those to the right (to the left), and in it
        // the paragraph at the top (at the foot). A column is beside the paragraph only when
        // some of it is level with it: a title above a table is not the foot of a column with
        // the table's left column of labels below it (Backspace at the very start of a document
        // joined the title to the word "Year" under it, and took both away).
        let side: Vec<usize> = self
            .page_slice(me.page)
            .filter(|n| {
                let other = &self.parts[*n];
                !self.is_marker(*n)
                    && if forward {
                        other.bounds[0] >= me.bounds[2] - 1.0
                    } else {
                        other.bounds[2] <= me.bounds[0] + 1.0
                    }
            })
            .collect();
        let level = |n: usize| {
            let b = self.parts[n].bounds;
            b[1] < me.bounds[3] && b[3] > me.bounds[1]
        };
        let beside: Vec<usize> = side
            .iter()
            .copied()
            .filter(|n| {
                side.iter()
                    .any(|m| level(*m) && self.parts[*m].shares_width(&self.parts[*n]))
            })
            .collect();
        if let Some(n) = self.column_end(&beside, forward) {
            return Some(n);
        }
        // The next page's first column (the last column of the page before).
        let page = if forward {
            me.page.checked_add(1)?
        } else {
            me.page.checked_sub(1)?
        };
        let all: Vec<usize> = self
            .page_slice(page)
            .filter(|n| !self.is_marker(*n))
            .collect();
        self.column_end(&all, forward).or(near)
    }

    /// Of `candidates` (places in `parts`), the paragraph at the top of the column furthest left
    /// (`first`), or at the foot of the one furthest right: the column is the paragraphs that
    /// share width with the one that gives its place.
    /// The paragraph nearest paragraph `i` that lies between it and `n` (below it and above `n`
    /// with `forward`; with no `n`, anywhere below it) in one column of text with no other
    /// beside it: a short line that shares no part of the width with `i` is in the same flow of
    /// text all the same. Down from the end of a date set to the right went past the heading
    /// under it, on the left, to the paragraph under that, and Up from the date went nowhere.
    fn between(&self, i: usize, n: Option<usize>, forward: bool) -> Option<usize> {
        let me = &self.parts[i];
        let page = me.page;
        let level =
            |a: &Part, b: &Part| a.bounds[1].max(b.bounds[1]) < a.bounds[3].min(b.bounds[3]) - 1.0;
        let on_page = || self.page_slice(page).filter(|o| !self.is_marker(*o));
        // Alone on its rows: not a column beside others.
        let alone = |c: usize| !on_page().any(|o| o != c && level(&self.parts[o], &self.parts[c]));
        // In a stretch of the page with one column: so is all that lies above and below it.
        let single = |c: usize| {
            alone(c)
                && on_page()
                    .filter(|o| self.parts[*o].shares_width(&self.parts[c]))
                    .all(alone)
        };
        let candidates = on_page().filter(|c| {
            let part = &self.parts[*c];
            let beyond = if forward {
                part.bounds[1] >= me.bounds[3] - 1.0
                    && n.is_none_or(|n| part.bounds[3] <= self.parts[n].bounds[1] + 1.0)
            } else {
                part.bounds[3] <= me.bounds[1] + 1.0
                    && n.is_none_or(|n| part.bounds[1] >= self.parts[n].bounds[3] - 1.0)
            };
            // In reading order between the two (what is selected goes by that order).
            let ordered = if forward {
                *c > i && n.is_none_or(|n| *c < n)
            } else {
                *c < i && n.is_none_or(|n| *c > n)
            };
            ordered && beyond && single(*c)
        });
        if forward {
            candidates.min_by(|a, b| self.parts[*a].bounds[1].total_cmp(&self.parts[*b].bounds[1]))
        } else {
            candidates.max_by(|a, b| self.parts[*a].bounds[3].total_cmp(&self.parts[*b].bounds[3]))
        }
    }

    fn column_end(&self, candidates: &[usize], first: bool) -> Option<usize> {
        // The paragraph that gives the column: furthest left for the first column, else furthest
        // right (a paragraph across the page holds the columns together, so it is no column's).
        let lead = if first {
            candidates
                .iter()
                .copied()
                .min_by(|a, b| self.parts[*a].bounds[0].total_cmp(&self.parts[*b].bounds[0]))?
        } else {
            candidates
                .iter()
                .copied()
                .max_by(|a, b| self.parts[*a].bounds[2].total_cmp(&self.parts[*b].bounds[2]))?
        };
        let column = candidates
            .iter()
            .copied()
            .filter(|n| self.parts[*n].shares_width(&self.parts[lead]));
        if first {
            column.min_by(|a, b| self.parts[*a].bounds[1].total_cmp(&self.parts[*b].bounds[1]))
        } else {
            column.max_by(|a, b| self.parts[*a].bounds[1].total_cmp(&self.parts[*b].bounds[1]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_beside_the_text_means_the_paragraph_level_with_it_in_its_column() {
        // A short title over a wide paragraph, and a second column on the right.
        let boxes = [
            [72.0, 72.0, 150.0, 86.0],
            [72.0, 90.0, 280.0, 160.0],
            [72.0, 180.0, 280.0, 220.0],
            [320.0, 72.0, 520.0, 400.0],
        ];
        let at = |x, y| nearest_box(&boxes, x, y).map(|n| n.0);
        assert_eq!(at(260.0, 80.0), Some(0), "right of the title");
        assert_eq!(at(40.0, 120.0), Some(1), "in the left margin");
        assert_eq!(
            at(200.0, 177.0),
            Some(2),
            "between two paragraphs, not the other column"
        );
        assert_eq!(
            at(200.0, 700.0),
            Some(2),
            "below the last one of the column"
        );
        assert_eq!(at(540.0, 300.0), Some(3), "right of the second column");
        assert_eq!(nearest_box(&[], 1.0, 1.0), None);
        // Right of and far below two short lines: the lower one, though the upper is wider.
        let short = [[72.0, 72.0, 225.0, 86.0], [72.0, 88.0, 165.0, 102.0]];
        assert_eq!(nearest_box(&short, 330.0, 330.0).map(|n| n.0), Some(1));
        // A title across both columns, far above: between the columns, the nearer one is meant.
        let wide = [[72.0, 20.0, 520.0, 40.0], boxes[1], boxes[3]];
        assert_eq!(nearest_box(&wide, 310.0, 140.0), Some((2, 10.0)));
    }
    use crate::editing::Format;

    /// The letters of a paragraph of one row: `text` from x = `left`, 10 points a letter, its
    /// top at `top`.
    fn letters(line: u32, text: &str, left: f64, top: f64) -> Vec<Letter> {
        text.chars()
            .enumerate()
            .filter(|(_, c)| !c.is_whitespace())
            .map(|(i, ch)| {
                let x = left + i as f64 * 10.0;
                Letter {
                    ch,
                    rect: [x, top, x + 10.0, top + 12.0],
                    line,
                }
            })
            .collect()
    }

    fn part(page: usize, block: usize, text: &str, left: f64, top: f64) -> Part {
        let width = text.chars().count() as f64 * 10.0;
        let draft = Draft::new(text.to_owned(), Vec::new());
        let bounds = [left, top, left + width, top + 12.0];
        Part::new(page, block, draft, String::new(), bounds)
    }

    const TEXTS: [(&str, f64, f64); 4] = [
        ("first one", 100.0, 100.0),
        ("2", 60.0, 130.0),
        ("second one", 100.0, 130.0),
        ("third one", 100.0, 160.0),
    ];

    /// Three paragraphs under each other, and a number left of the second.
    fn page(page: usize) -> Vec<Part> {
        TEXTS
            .iter()
            .enumerate()
            .map(|(i, (text, left, top))| part(page, i, text, *left, *top))
            .collect()
    }

    fn page_letters() -> Vec<Letter> {
        TEXTS
            .iter()
            .enumerate()
            .flat_map(|(i, (text, left, top))| letters(i as u32, text, *left, *top))
            .collect()
    }

    /// A selection on page 0 from byte `at` of paragraph `block` to the point `to`.
    fn span(block: usize, at: usize, to: (f64, f64)) -> Span {
        let anchor = Place { page: 0, block, at };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.set_letters(0, &page_letters());
        assert!(span.point_to(0, to.0, to.1));
        span
    }

    #[test]
    fn the_list_button_marks_every_selected_paragraph_counting_up_and_takes_the_marks_away_again() {
        // From the first paragraph into the third; the number in the margin is no item.
        let mut span = span(0, 2, (150.0, 166.0));
        let texts =
            |restyled: &[Restyled]| restyled.iter().map(|r| r.text.clone()).collect::<Vec<_>>();
        let done = span.format(FormatChange::ToggleBulletList);
        assert_eq!(texts(&done), ["• first one", "• second one", "• third one"]);
        let done = span.format(FormatChange::ToggleNumberedList);
        assert_eq!(
            texts(&done),
            ["1. first one", "2. second one", "3. third one"]
        );
        // Every paragraph is a numbered item: the button takes the numbers away.
        let done = span.format(FormatChange::ToggleNumberedList);
        assert_eq!(texts(&done), ["first one", "second one", "third one"]);
        // With some of them items already, the others become items too.
        span.format(FormatChange::ToggleBulletList);
        span.parts[2].draft.set_list_marker(None);
        let done = span.format(FormatChange::ToggleBulletList);
        assert_eq!(texts(&done), ["• first one", "• second one", "• third one"]);
    }

    #[test]
    fn a_drag_into_the_next_paragraph_selects_the_end_of_one_and_the_start_of_the_other() {
        // From before "one" in the first to after "second" in the paragraph under it. The
        // number of the second paragraph goes with it.
        let span = span(0, 6, (160.0, 136.0));
        assert_eq!(span.text(), "one\n2 second");
        assert_eq!(span.boxes(0).len(), 3);
    }

    #[test]
    fn a_drag_that_starts_beside_the_text_starts_at_the_nearest_letter() {
        let parts = page(0);
        let y = parts[0].bounds[1] + 2.0;
        let left = parts[0].bounds[0];
        // Pressed left of the first paragraph's first row, on the blank margin.
        let mut span = Span::from_point(0, parts, left - 15.0, y).unwrap();
        span.set_letters(0, &page_letters());
        assert_eq!((span.anchor.block, span.anchor.at), (0, 0));
        assert!(span.is_empty());
        // Dragged to the right, along the row: the row's letters up to there are selected.
        assert!(span.point_to(0, left + 30.0, y));
        assert_eq!(span.text(), "fir");
    }

    #[test]
    fn a_paragraph_given_again_with_a_shorter_text_keeps_the_selection_inside_it() {
        // Selected from "second one" (byte 7) to the end of "third one"; then the engine hands
        // back page 0 with the last paragraphs shorter (text moved to the next page).
        let mut span = span(2, 7, (190.0, 166.0));
        assert_eq!(span.text(), "one\nthird one");
        let mut shorter = page(0);
        shorter[2].draft = Draft::new("sec".to_owned(), Vec::new());
        shorter[3].draft = Draft::new("th".to_owned(), Vec::new());
        span.add_page(0, shorter);
        // Neither asking for the style nor changing it may index past the new texts.
        let _ = span.style();
        let _ = span.active_style();
        let done = span.format(FormatChange::Bold);
        assert!(done.iter().all(|r| r.text.len() <= 3));
        assert!(span.text().len() <= 6);
    }

    #[test]
    fn a_drag_upwards_selects_the_same_text() {
        let span = span(2, 6, (160.0, 106.0));
        assert_eq!(span.text(), "one\n2 second");
    }

    #[test]
    fn the_number_of_the_first_paragraph_stays_out() {
        let span = span(2, 0, (150.0, 166.0));
        assert_eq!(span.text(), "second one\nthird");
    }

    #[test]
    fn paragraphs_between_the_two_are_selected_whole_with_their_numbers() {
        let span = span(0, 6, (150.0, 166.0));
        assert_eq!(span.text(), "one\n2 second one\nthird");
    }

    #[test]
    fn dragging_back_into_the_first_paragraph_selects_inside_it() {
        let mut span = span(0, 6, (160.0, 136.0));
        assert!(span.point_to(0, 100.0, 106.0));
        assert_eq!(span.text(), "first ");
        assert!(span.point_to(0, 160.0, 106.0));
        assert!(span.is_empty());
    }

    #[test]
    fn a_point_on_a_page_whose_letters_are_not_known_waits() {
        let mut span = span(0, 6, (160.0, 136.0));
        span.add_page(1, page(1));
        assert!(!span.point_to(1, 160.0, 106.0));
        assert_eq!(span.text(), "one\n2 second");
        assert_eq!(span.needs_letters(), Vec::<usize>::new());
        span.set_letters(1, &page_letters());
        assert!(span.point_to(1, 150.0, 106.0));
        // The rest of page 0 and the start of page 1.
        assert_eq!(span.text(), "one\n2 second one\nthird one\nfirst");
        assert_eq!(span.boxes(1).len(), 1);
    }

    #[test]
    fn removing_joins_the_two_ends_into_the_first_paragraph() {
        let span = span(0, 6, (150.0, 166.0));
        let removal = span.removal("").expect("text is selected");
        let mut emptied = removal.emptied;
        emptied.sort_unstable();
        // The number, the second paragraph and the third (its rest moved to the first).
        assert_eq!(emptied, [(0, 1), (0, 2), (0, 3)]);
        let kept = removal.kept.expect("the first paragraph stays");
        assert_eq!((kept.page, kept.block), (0, 0));
        assert_eq!(kept.original, "first one");
        assert_eq!(kept.draft.text, "first  one");
        assert_eq!(kept.draft.cursor, 6);
    }

    #[test]
    fn backspace_at_a_paragraphs_start_and_delete_at_its_end_join_it_to_its_neighbour() {
        // Backspace: from the start of "third one" back to the end of "second one" (the
        // number between them is passed over and goes with the joined paragraph).
        let anchor = Place {
            page: 0,
            block: 3,
            at: 0,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.move_head(Move::Left, None);
        assert_eq!((span.head().block, span.head().at), (2, 10));
        let removal = span.removal("").expect("the ends differ");
        assert_eq!(removal.emptied, [(0, 3)]);
        let kept = removal.kept.expect("the upper paragraph stays");
        assert_eq!(
            (kept.block, kept.draft.text.as_str()),
            (2, "second onethird one")
        );
        assert_eq!(kept.draft.cursor, 10);
        // Delete: from the end of "first one" to the start of the paragraph under it.
        let anchor = Place {
            page: 0,
            block: 0,
            at: 9,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.move_head(Move::Right, None);
        assert_eq!((span.head().block, span.head().at), (2, 0));
        let kept = span.removal("").and_then(|r| r.kept).expect("it stays");
        assert_eq!(
            (kept.block, kept.draft.text.as_str()),
            (0, "first onesecond one")
        );
        assert_eq!(kept.draft.cursor, 9);
    }

    #[test]
    fn typing_over_the_selection_puts_the_letters_where_the_ends_meet() {
        let span = span(0, 6, (150.0, 166.0));
        let kept = span.removal("X").and_then(|r| r.kept).expect("it stays");
        assert_eq!(kept.draft.text, "first X one");
        assert_eq!(kept.draft.cursor, 7);
    }

    #[test]
    fn a_paragraph_with_nothing_left_goes_too() {
        let mut all = Span::all(0, page(0)).expect("the page has text");
        assert_eq!(all.text(), "first one\n2 second one\nthird one");
        let removal = all.removal("").expect("text is selected");
        assert!(removal.kept.is_none());
        assert_eq!(removal.emptied.len(), 4);
        // Typed over, the first paragraph holds the typed text.
        let kept = all.removal("new").and_then(|r| r.kept).expect("it stays");
        assert_eq!(kept.draft.text, "new");
        all.set_letters(0, &page_letters());
        assert_eq!(all.boxes(0).len(), 4);
    }

    #[test]
    fn a_step_back_from_a_title_does_not_go_to_a_label_below_it() {
        // A centred title at the top, and under it a table: its labels down the left side
        // ("Year", "1965") and a column of figures. The engine numbers the title first.
        let parts = vec![
            part(0, 0, "Performance", 200.0, 50.0),
            part(0, 1, "Change", 400.0, 70.0),
            part(0, 2, "Year", 40.0, 106.0),
            part(0, 3, "1965", 40.0, 120.0),
        ];
        let start = Place {
            page: 0,
            block: 0,
            at: 0,
        };
        let mut span = Span::new(parts, start).expect("the paragraph is on the page");
        span.move_head(Move::Left, None);
        assert_eq!(
            span.head(),
            start,
            "the start of the document: nowhere to go"
        );
        // Paragraphs further apart than one step are not next to each other: joining them
        // would take away everything between.
        let year = Place {
            page: 0,
            block: 2,
            at: 4,
        };
        assert!(!span.next_to(start, year, false));
        assert!(!span.next_to(year, start, false));
        let change = Place {
            page: 0,
            block: 1,
            at: 6,
        };
        assert!(span.next_to(year, change, false));
        assert!(span.next_to(change, year, true));
    }

    #[test]
    fn backspace_joins_to_the_heading_right_above_though_the_page_draws_it_last() {
        // The order a textbook draws in: the text of two sections, then their headings.
        let boxes = [
            ("text of the first", 130.0),
            ("text of the second", 230.0),
            ("under it all", 400.0),
            ("first heading", 100.0),
            ("second heading", 200.0),
            ("third heading", 300.0),
            ("text of the third", 330.0),
        ];
        let parts = boxes
            .iter()
            .enumerate()
            .map(|(i, (text, top))| part(0, i, text, 100.0, *top))
            .collect();
        let at = Place {
            page: 0,
            block: 1,
            at: 0,
        };
        let mut span = Span::new(parts, at).unwrap();
        span.add_page(1, page(1));
        let before = span.head();
        span.move_head(Move::Left, None);
        assert_eq!(
            span.head(),
            Place {
                page: 0,
                block: 4,
                at: 14
            }
        );
        assert!(span.next_to(before, span.head(), false));
        let removal = span.removal("").unwrap();
        assert_eq!(removal.emptied, [(0, 1)]);
        let kept = removal.kept.unwrap();
        assert_eq!(
            (kept.block, kept.draft.text.as_str()),
            (4, "second headingtext of the second")
        );
        // Both numbered after the text under them.
        let order: Vec<usize> = span.parts.iter().map(|p| p.block).collect();
        assert_eq!(order[..7], [3, 0, 4, 1, 5, 6, 2]);
    }

    #[test]
    fn the_joined_text_keeps_its_own_looks() {
        let bold = Format {
            bold: true,
            ..Format::default()
        };
        let mut parts = page(0);
        parts[3].draft = Draft::new("third one".to_owned(), vec![bold]);
        let anchor = Place {
            page: 0,
            block: 0,
            at: 6,
        };
        let mut span = Span::new(parts, anchor).expect("the paragraph is on the page");
        span.set_letters(0, &page_letters());
        assert!(span.point_to(0, 150.0, 166.0));
        // A paragraph that is bold all through, joined onto a plain one, stays bold, as in
        // Google Docs (see `Draft::joined`): its letters are sent as bold.
        let kept = span.removal("").and_then(|r| r.kept).expect("it stays");
        let ranges = kept.draft.ranges();
        assert!(ranges.iter().any(|r| r.bold == Some(true)), "{ranges:?}");
    }

    #[test]
    fn formatting_changes_every_selected_paragraph() {
        let mut span = span(0, 6, (160.0, 136.0));
        assert_eq!(span.style(), Some((false, false)));
        let restyled = span.format(FormatChange::Bold);
        let blocks: Vec<usize> = restyled.iter().map(|r| r.block).collect();
        assert_eq!(blocks, [0, 1, 2]);
        assert_eq!(restyled[0].ranges[0].range, 6..9);
        assert_eq!(restyled[2].ranges[0].range, 0..6);
        assert_eq!(span.style(), Some((true, false)));
    }

    #[test]
    fn shift_and_the_arrows_go_on_into_the_next_paragraph_past_the_number() {
        let anchor = Place {
            page: 0,
            block: 0,
            at: 8,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.set_letters(0, &page_letters());
        span.move_head(Move::Right, None);
        assert_eq!(span.text(), "e");
        // The end of the paragraph, then the start of the next one, then its first letter.
        span.move_head(Move::Right, None);
        assert_eq!(span.head().block, 2);
        assert_eq!(span.text(), "e\n2");
        span.move_head(Move::Right, None);
        assert_eq!(span.text(), "e\n2 s");
        span.move_head(Move::Left, None);
        span.move_head(Move::Left, None);
        assert_eq!((span.head().block, span.head().at), (0, 9));
        // Down from the first paragraph's end: the same place across in the one below.
        span.move_head(Move::Down, None);
        assert_eq!((span.head().block, span.head().at), (2, 9));
    }

    /// A title, a date set to the right, a short heading on the left and a paragraph: the date and
    /// the heading share no part of the width, and the arrows go from one to the other all the
    /// same, both ways.
    #[test]
    fn the_arrows_go_between_lines_that_share_no_width() {
        let parts = || {
            vec![
                part(0, 0, "Annual Report", 100.0, 100.0),
                part(0, 1, "15 December", 400.0, 115.0),
                part(0, 2, "Intro", 100.0, 130.0),
                part(
                    0,
                    3,
                    "This report describes the work of the year",
                    100.0,
                    145.0,
                ),
            ]
        };
        let at = |block: usize, at: usize| Place { page: 0, block, at };
        // From the date's end.
        let mut span = Span::new(parts(), at(1, 11)).expect("the paragraph is on the page");
        span.move_head(Move::Down, None);
        assert_eq!(span.head().block, 2);
        span.move_head(Move::Down, None);
        assert_eq!(span.head().block, 3);
        let mut span = Span::new(parts(), at(2, 0)).expect("the paragraph is on the page");
        span.move_head(Move::Up, None);
        assert_eq!(span.head().block, 1);
        span.move_head(Move::Up, None);
        assert_eq!(span.head().block, 0);
    }

    /// A figure's label numbered after the text under the figure: Down from the text goes on
    /// down, not up to the label.
    #[test]
    fn down_never_goes_up_to_a_label_numbered_later() {
        let parts = vec![
            part(0, 0, "Text under the figure", 100.0, 300.0),
            part(0, 1, "2p", 100.0, 100.0),
            part(0, 2, "More text below", 100.0, 330.0),
        ];
        let end = Place {
            page: 0,
            block: 0,
            at: "Text under the figure".len(),
        };
        let mut span = Span::new(parts, end).expect("the paragraph is on the page");
        span.move_head(Move::Down, None);
        assert_eq!(span.head().block, 2);
    }

    #[test]
    fn the_arrows_go_on_to_the_next_page() {
        let anchor = Place {
            page: 0,
            block: 3,
            at: 9,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.add_page(1, page(1));
        span.move_head(Move::Right, None);
        assert_eq!((span.head().page, span.head().block), (1, 0));
        assert_eq!(span.needs_letters(), [0, 1]);
        span.move_head(Move::Right, None);
        assert_eq!(span.text(), "f");
        assert_eq!(span.edge(false), anchor);
    }

    /// Two columns on each page: the arrows go from the foot of the left column to the top of the
    /// right one, and from the foot of the right one to the top of the left column of the next
    /// page, and back the same way.
    #[test]
    fn the_arrows_go_from_one_column_to_the_next() {
        let columns = |page: usize| -> Vec<Part> {
            vec![
                part(page, 0, "left column top", 50.0, 100.0),
                part(page, 1, "left column foot", 50.0, 300.0),
                part(page, 2, "right column top", 350.0, 100.0),
                part(page, 3, "right column foot", 350.0, 300.0),
            ]
        };
        let start = |page: usize, block: usize, at: usize| {
            let mut span = Span::new(columns(page), Place { page, block, at })
                .expect("the paragraph is on the page");
            for other in [0, 1, 2] {
                if other != page {
                    span.add_page(other, columns(other));
                }
            }
            span
        };
        // Right from the end of a column's foot.
        let mut span = start(1, 1, "left column foot".len());
        span.move_head(Move::Right, None);
        assert_eq!((span.head().page, span.head().block), (1, 2));
        let mut span = start(1, 3, "right column foot".len());
        span.move_head(Move::Right, None);
        assert_eq!((span.head().page, span.head().block), (2, 0));
        // Left from the start of a column's top.
        let mut span = start(1, 2, 0);
        span.move_head(Move::Left, None);
        assert_eq!((span.head().page, span.head().block), (1, 1));
        let mut span = start(1, 0, 0);
        span.move_head(Move::Left, None);
        assert_eq!((span.head().page, span.head().block), (0, 3));
    }

    /// Backspace at the top of the right column joins the foot of the left column only: the
    /// paragraphs of the left column are not between the two, whatever their heights.
    #[test]
    fn a_join_across_columns_takes_nothing_else_with_it() {
        let parts = vec![
            part(0, 0, "left column top", 50.0, 100.0),
            part(0, 1, "left column mid", 50.0, 200.0),
            part(0, 2, "left column foot", 50.0, 300.0),
            part(0, 3, "right column top", 350.0, 100.0),
            part(0, 4, "right column mid", 350.0, 200.0),
        ];
        let at = Place {
            page: 0,
            block: 3,
            at: 0,
        };
        let mut span = Span::new(parts, at).expect("the paragraph is on the page");
        span.move_head(Move::Left, None);
        assert_eq!((span.head().block, span.head().at), (2, 16));
        let removal = span.removal("").expect("the ends differ");
        assert_eq!(removal.emptied, [(0, 3)]);
        let kept = removal.kept.expect("the foot stays");
        assert_eq!(kept.draft.text, "left column footright column top");
    }

    #[test]
    fn underline_and_rich_text_work_across_paragraphs() {
        let mut span = span(0, 6, (160.0, 136.0));
        assert_eq!(span.active_style().map(|s| s.underline), Some(false));
        let restyled = span.format(FormatChange::Underline);
        assert_eq!(restyled.len(), 3);
        assert_eq!(restyled[0].ranges[0].underline, Some(true));
        assert_eq!(span.active_style().map(|s| s.underline), Some(true));
        let (text, fmts) = span.rich_text();
        assert_eq!(text, "one\n2 second");
        assert_eq!(text.chars().count(), fmts.len());
        assert!(fmts.iter().all(|f| f.underline));
    }

    #[test]
    fn jumps_go_to_the_ends_of_the_text_and_between_paragraph_starts() {
        let anchor = Place {
            page: 0,
            block: 0,
            at: 3,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.jump_head(Jump::NextParagraph);
        assert_eq!(
            (span.head().block, span.head().at),
            (2, 0),
            "past the number"
        );
        span.jump_head(Jump::End);
        assert_eq!((span.head().block, span.head().at), (3, 9));
        span.jump_head(Jump::PreviousParagraph);
        assert_eq!(
            (span.head().block, span.head().at),
            (3, 0),
            "own start first"
        );
        span.jump_head(Jump::PreviousParagraph);
        assert_eq!((span.head().block, span.head().at), (2, 0));
        span.jump_head(Jump::Start);
        assert_eq!((span.head().block, span.head().at), (0, 0));
        span.jump_head(Jump::PreviousParagraph);
        assert_eq!(span.head().block, 0, "nothing before the first one");
    }
    #[test]
    fn the_end_of_the_text_is_in_the_right_column_when_it_comes_after_the_left_one() {
        // On page 1 the right column starts higher than the left one ends: reading order, not
        // the place on the page, says which paragraph is last.
        let anchor = Place {
            page: 0,
            block: 0,
            at: 3,
        };
        let mut span = Span::new(page(0), anchor).expect("the paragraph is on the page");
        span.add_page(
            1,
            vec![
                part(1, 0, "left column", 50.0, 100.0),
                part(1, 1, "left end", 50.0, 400.0),
                part(1, 2, "right column", 350.0, 100.0),
                part(1, 3, "right end", 350.0, 300.0),
            ],
        );
        span.jump_head(Jump::End);
        assert_eq!((span.head().page, span.head().block), (1, 3));
    }

    /// A paragraph that ends with an empty row (typed and read back): the arrows stop on the row
    /// between it and the paragraph below, in both directions.
    #[test]
    fn the_arrows_stop_on_the_empty_row_a_paragraph_ends_with() {
        let parts = || {
            vec![
                part(0, 0, "Alpha\n", 100.0, 100.0),
                part(0, 1, "Third", 100.0, 130.0),
            ]
        };
        let at = |block, at| Place { page: 0, block, at };
        // Right from the end of "Alpha": onto the empty row, and from there into "Third".
        let mut span = Span::new(parts(), at(0, 5)).expect("the paragraph is on the page");
        span.move_head(Move::Right, None);
        assert_eq!(span.head(), at(0, 6));
        span.move_head(Move::Right, None);
        assert_eq!(span.head(), at(1, 0));
        // Left from the start of "Third": onto the empty row, then up to the end of "Alpha".
        span.move_head(Move::Left, None);
        assert_eq!(span.head(), at(0, 6));
        span.move_head(Move::Left, None);
        assert_eq!(span.head(), at(0, 5));
        // Without the empty row nothing is in between.
        let mut plain = parts();
        plain[0] = part(0, 0, "Alpha", 100.0, 100.0);
        let mut span = Span::new(plain, at(1, 0)).expect("the paragraph is on the page");
        span.move_head(Move::Left, None);
        assert_eq!(span.head(), at(0, 5));
    }

    /// Backspace at the start of a paragraph whose paragraph above ends with an empty row takes
    /// that row away; the two stay two paragraphs.
    #[test]
    fn backspace_after_an_empty_row_takes_the_row_away_and_joins_nothing() {
        let parts = vec![
            part(0, 0, "Alpha\n", 100.0, 100.0),
            part(0, 1, "Third", 100.0, 130.0),
        ];
        let mut span = Span::new(
            parts,
            Place {
                page: 0,
                block: 1,
                at: 0,
            },
        )
        .expect("the paragraph is on the page");
        span.move_head(Move::Left, None);
        assert_eq!(
            span.head(),
            Place {
                page: 0,
                block: 0,
                at: 6
            }
        );
        let removal = span.removal("").expect("a step back is a removal");
        assert!(removal.emptied.is_empty());
        let kept = removal.kept.expect("the paragraph above stays");
        assert_eq!((kept.block, kept.draft.text.as_str()), (0, "Alpha"));
    }

    #[test]
    fn the_boxes_for_a_link_leave_the_paragraphs_end_unmarked() {
        let span = span(1, 0, (80.0, 45.0));
        let width = |boxes: Vec<[f64; 4]>| boxes.iter().map(|b| b[2] - b[0]).sum::<f64>();
        assert!(width(span.boxes(0)) > width(span.text_boxes(0)) + 1.0);
    }
}
