//! Search in the document and its table of contents: the parts that need no window.
//!
//! The engine finds the words in a page's text layer (`PageText::find`: case ignored, a line
//! break counts as one space, a word divided by a hyphen at a line end is found whole, a
//! ligature matches its letters). Here the glyphs it names become boxes to highlight, the
//! matches of all pages are counted and stepped through, and the outline is laid out as a flat
//! list.

use pdfcraft_render::{OutlineItem, PageText};

/// One match on a page: the boxes to highlight, one per line it runs over, in page points
/// (y down), the same space as the editing cursor's letters.
pub type Hit = Vec<[f64; 4]>;

/// First and last glyph centres of a match, in view space (points, y down).
pub type MatchAnchor = ([f32; 2], [f32; 2]);

/// The matches of `query` on a page, in reading order (by the text layer's lines, then from
/// the left). Spaces at the ends of the query do not count; an empty query finds nothing.
#[cfg(test)]
pub fn page_hits(text: &PageText, query: &str) -> Vec<Hit> {
    page_hits_opts(text, query, false, false).0
}

/// Like [`page_hits`], with case-sensitivity and whole-word options, also returning each match's
/// first and last glyph centres (for [`pdfcraft_engine::find_replace::Which::At`]).
pub fn page_hits_opts(
    text: &PageText,
    query: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> (Vec<Hit>, Vec<MatchAnchor>) {
    let query = query.trim();
    if query.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let centre = |r: [f32; 4]| [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0];
    let mut hits: Vec<(u32, f64, Hit, MatchAnchor)> = text
        .find_opts(query, case_sensitive, whole_words)
        .into_iter()
        .filter_map(|range| {
            let mut first_rect = None;
            let mut last_rect = None;
            let pieces: Vec<(u32, [f64; 4])> = range
                .filter_map(|i| {
                    let glyph = text.glyphs.get(i)?;
                    if first_rect.is_none() {
                        first_rect = Some(glyph.rect);
                    }
                    last_rect = Some(glyph.rect);
                    let line = text.line_of.get(i).copied().unwrap_or(0);
                    Some((line, glyph.rect.map(f64::from)))
                })
                .collect();
            let boxes = merge_by_line(&pieces);
            let (line, _) = pieces.first()?;
            let left = boxes.first()?[0];
            let anchor = (centre(first_rect?), centre(last_rect?));
            Some((*line, left, boxes, anchor))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut out_boxes = Vec::with_capacity(hits.len());
    let mut out_anchors = Vec::with_capacity(hits.len());
    for (_, _, boxes, anchor) in hits {
        out_boxes.push(boxes);
        out_anchors.push(anchor);
    }
    (out_boxes, out_anchors)
}

/// One box per run of glyphs on the same line: the smallest box around them.
pub fn merge_by_line(pieces: &[(u32, [f64; 4])]) -> Vec<[f64; 4]> {
    let mut out: Vec<(u32, [f64; 4])> = Vec::new();
    for &(line, r) in pieces {
        let r = [
            r[0].min(r[2]),
            r[1].min(r[3]),
            r[0].max(r[2]),
            r[1].max(r[3]),
        ];
        match out.last_mut() {
            Some((l, b)) if *l == line => {
                *b = [
                    b[0].min(r[0]),
                    b[1].min(r[1]),
                    b[2].max(r[2]),
                    b[3].max(r[3]),
                ];
            }
            _ => out.push((line, r)),
        }
    }
    out.into_iter().map(|(_, b)| b).collect()
}

/// The matches of one search over the whole document, gathered page by page.
#[derive(Clone, Debug)]
pub struct Results {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    /// Per page: its matches, or `None` while its text has not been searched (yet, or again
    /// after an edit).
    pages: Vec<Option<Vec<Hit>>>,
    /// First/last glyph centres for each match on each searched page (for Replace current).
    anchors: Vec<Option<Vec<MatchAnchor>>>,
    /// The page the search started from: pages are searched from here on, and the first match
    /// from here on is picked by itself.
    start: usize,
    /// The current match: its page, and its number among that page's matches.
    current: Option<(usize, usize)>,
    /// A match was picked (by itself or by stepping); none is picked by itself after that.
    picked: bool,
}

impl Results {
    #[cfg(test)]
    pub fn new(query: &str, page_count: usize, start: usize) -> Self {
        Self::new_opts(query, false, false, page_count, start)
    }

    pub fn new_opts(
        query: &str,
        case_sensitive: bool,
        whole_words: bool,
        page_count: usize,
        start: usize,
    ) -> Self {
        Self {
            query: query.trim().to_owned(),
            case_sensitive,
            whole_words,
            pages: vec![None; page_count],
            anchors: vec![None; page_count],
            start: start.min(page_count.saturating_sub(1)),
            current: None,
            picked: false,
        }
    }

    /// The current match's page and first/last glyph centres (for `Which::At`).
    pub fn current_anchor(&self) -> Option<(usize, [f32; 2], [f32; 2])> {
        let (page, i) = self.current?;
        let &(start, end) = self.anchors.get(page)?.as_ref()?.get(i)?;
        Some((page, start, end))
    }

    /// The matches found so far.
    pub fn count(&self) -> usize {
        self.pages.iter().flatten().map(Vec::len).sum()
    }

    /// Whether some page has not been searched yet.
    pub fn pending(&self) -> bool {
        self.pages.iter().any(Option::is_none)
    }

    /// The pages still to search, starting at the search's first page and wrapping round.
    pub fn wanted(&self) -> Vec<usize> {
        let n = self.pages.len();
        (0..n)
            .map(|k| (self.start + k) % n)
            .filter(|&p| self.pages[p].is_none())
            .collect()
    }

    /// Page `page`'s matches, if it has been searched.
    pub fn hits(&self, page: usize) -> Option<&[Hit]> {
        self.pages.get(page)?.as_deref()
    }

    /// The current match as page and number on that page.
    pub fn current(&self) -> Option<(usize, usize)> {
        self.current
    }

    /// The current match's number among all matches found so far, from 0.
    pub fn current_index(&self) -> Option<usize> {
        let (page, i) = self.current?;
        let before: usize = self.pages[..page].iter().flatten().map(Vec::len).sum();
        Some(before + i)
    }

    /// The match at number `index` among all matches found so far.
    fn at(&self, index: usize) -> Option<(usize, usize)> {
        let mut left = index;
        for (page, hits) in self.pages.iter().enumerate() {
            let n = hits.as_ref().map_or(0, Vec::len);
            if left < n {
                return Some((page, left));
            }
            left -= n;
        }
        None
    }

    /// Takes page `page`'s matches. If the current match is on that page it keeps its number
    /// there when it still exists, else the page's last match, else there is none.
    #[cfg(test)]
    pub fn set_page(&mut self, page: usize, hits: Vec<Hit>) {
        self.set_page_with_anchors(page, hits, Vec::new());
    }

    /// Like [`Self::set_page`], also storing each match's first/last glyph centres.
    pub fn set_page_with_anchors(
        &mut self,
        page: usize,
        hits: Vec<Hit>,
        anchors: Vec<MatchAnchor>,
    ) {
        let Some(slot) = self.pages.get_mut(page) else {
            return;
        };
        let n = hits.len();
        *slot = Some(hits);
        if let Some(a) = self.anchors.get_mut(page) {
            *a = Some(anchors);
        }
        if let Some((p, i)) = self.current
            && p == page
        {
            self.current = (n > 0).then(|| (p, i.min(n - 1)));
        }
    }

    /// Page `page` changed: its matches are gone until it is searched again.
    pub fn forget(&mut self, page: usize) {
        if let Some(slot) = self.pages.get_mut(page) {
            *slot = None;
        }
        if let Some(a) = self.anchors.get_mut(page) {
            *a = None;
        }
    }

    /// The pages were deleted, moved or added (see `PageMap`): the matches of pages whose
    /// content is still there go with their pages, new pages are searched. The current
    /// match stays if its page is still there.
    pub fn remap(&mut self, map: &crate::pagemap::PageMap) {
        self.pages = map.carry(&self.pages);
        self.anchors = map.carry(&self.anchors);
        self.current = self
            .current
            .and_then(|(page, i)| map.position_of(page).map(|p| (p, i)));
        self.start = map.follow(self.start);
    }

    /// Every page changed.
    pub fn forget_all(&mut self) {
        self.pages.iter_mut().for_each(|p| *p = None);
        self.anchors.iter_mut().for_each(|a| *a = None);
    }

    /// Picks the first match from the search's first page on (wrapping round), once that is
    /// known for sure: every page from the first one up to it has been searched. Only once per
    /// search, and not after the matches were stepped through. Returns the match picked.
    pub fn pick_first(&mut self) -> Option<(usize, usize)> {
        if self.picked {
            return None;
        }
        let n = self.pages.len();
        for k in 0..n {
            let page = (self.start + k) % n;
            match &self.pages[page] {
                None => return None,
                Some(hits) if !hits.is_empty() => {
                    self.picked = true;
                    self.current = Some((page, 0));
                    return self.current;
                }
                Some(_) => {}
            }
        }
        None
    }

    /// Steps to the next (or previous) match, wrapping round at the ends. With no current
    /// match it goes to the first match from the search's first page on (or the last before
    /// it). Returns the new current match; `None` when nothing has been found.
    pub fn step(&mut self, forward: bool) -> Option<(usize, usize)> {
        let count = self.count();
        if count == 0 {
            return None;
        }
        let index = match self.current_index() {
            Some(i) => step_index(i, count, forward),
            None => {
                // Where the search's first page starts among all matches.
                let from: usize = self.pages[..self.start]
                    .iter()
                    .flatten()
                    .map(Vec::len)
                    .sum();
                if forward {
                    from % count
                } else {
                    (from + count - 1) % count
                }
            }
        };
        self.picked = true;
        self.current = self.at(index);
        self.current
    }
}

/// The number one step on from `index` among `count`, wrapping round at both ends.
pub fn step_index(index: usize, count: usize, forward: bool) -> usize {
    if count == 0 {
        return 0;
    }
    let index = index.min(count - 1);
    if forward {
        (index + 1) % count
    } else {
        (index + count - 1) % count
    }
}

/// One line of the table of contents.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineEntry {
    /// 0 for a top-level entry, 1 for one under it, and so on.
    pub depth: usize,
    pub title: String,
    /// The page it goes to, from 0.
    pub page: usize,
}

/// The outline as a flat list in reading order. An entry that goes to no page of the document
/// is left out; the entries under it move up one level, so the nesting stays whole.
/// Whitespace in a title (line breaks, tabs, runs of spaces) becomes single spaces.
pub fn flatten_outline(items: &[OutlineItem], page_count: usize) -> Vec<OutlineEntry> {
    let mut out = Vec::new();
    // Each open level: its items, the next one to list, and the depth its entries get.
    let mut levels: Vec<(&[OutlineItem], usize, usize)> = vec![(items, 0, 0)];
    while let Some(top) = levels.last_mut() {
        let (list, next, depth) = *top;
        let Some(item) = list.get(next) else {
            levels.pop();
            continue;
        };
        top.1 += 1;
        let kept = item
            .page
            .filter(|&p| p < page_count)
            .map(|page| OutlineEntry {
                depth,
                title: item.title.split_whitespace().collect::<Vec<_>>().join(" "),
                page,
            });
        let child_depth = if kept.is_some() { depth + 1 } else { depth };
        out.extend(kept);
        if !item.children.is_empty() {
            levels.push((&item.children, 0, child_depth));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_render::TextGlyph;

    /// A text layer with one glyph per character, 10 points wide each, and lines 20 points
    /// apart. Words are separated by spaces, lines by '\n'.
    fn layer(text: &str) -> PageText {
        let mut page = PageText::default();
        for (line, words) in text.split('\n').enumerate() {
            let mut x = 0.0f32;
            let y = line as f32 * 20.0;
            for (w, word) in words.split(' ').enumerate() {
                for (c, ch) in word.chars().enumerate() {
                    page.glyphs.push(TextGlyph {
                        text: ch.to_string(),
                        rect: [x, y, x + 10.0, y + 12.0],
                        quad: [[x, y + 12.0], [x + 10.0, y + 12.0], [x + 10.0, y], [x, y]],
                        direction: [1.0, 0.0],
                    });
                    page.line_of.push(line as u32);
                    page.space_before.push(w > 0 && c == 0);
                    x += 10.0;
                }
                x += 5.0;
            }
        }
        page
    }

    #[test]
    fn finds_every_match_ignoring_case() {
        let page = layer("Humira and HUMIRA\nhumira");
        assert_eq!(page_hits(&page, "humira").len(), 3);
        assert_eq!(page_hits(&page, "HuMiRa").len(), 3);
    }

    #[test]
    fn empty_query_finds_nothing() {
        let page = layer("some text");
        assert!(page_hits(&page, "").is_empty());
        assert!(page_hits(&page, "   ").is_empty());
    }

    #[test]
    fn turkish_letters_do_not_break_the_search() {
        let page = layer("İSTANBUL ve ırmak IĞDIR");
        assert_eq!(page_hits(&page, "istanbul").len(), 1);
        assert_eq!(page_hits(&page, "İstanbul").len(), 1);
        assert_eq!(page_hits(&page, "ırmak").len(), 1);
        assert_eq!(page_hits(&page, "ığdır").len(), 1);
        assert!(page_hits(&page, "ş").is_empty());
    }

    #[test]
    fn a_match_runs_across_a_line_break_and_gets_a_box_per_line() {
        let page = layer("the quick\nbrown fox");
        let hits = page_hits(&page, "quick brown");
        assert_eq!(hits.len(), 1);
        // "quick" on the first line from x 35 to 85, "brown" on the second from 0 to 50.
        assert_eq!(
            hits[0],
            vec![[35.0, 0.0, 85.0, 12.0], [0.0, 20.0, 50.0, 32.0]]
        );
    }

    #[test]
    fn a_word_divided_at_the_line_end_is_found_whole() {
        let page = layer("adali-\nmumab is");
        let hits = page_hits(&page, "adalimumab");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].len(), 2);
    }

    #[test]
    fn hits_come_in_reading_order() {
        let page = layer("b a\na b");
        let hits = page_hits(&page, "a");
        let tops: Vec<(f64, f64)> = hits.iter().map(|h| (h[0][1], h[0][0])).collect();
        assert_eq!(tops, vec![(0.0, 15.0), (20.0, 0.0)]);
    }

    #[test]
    fn boxes_merge_per_line_and_accept_either_corner_order() {
        let pieces = [
            (0, [0.0, 0.0, 10.0, 12.0]),
            (0, [20.0, 12.0, 10.0, 1.0]),
            (1, [0.0, 20.0, 5.0, 30.0]),
            (1, [5.0, 18.0, 9.0, 31.0]),
        ];
        assert_eq!(
            merge_by_line(&pieces),
            vec![[0.0, 0.0, 20.0, 12.0], [0.0, 18.0, 9.0, 31.0]]
        );
        assert!(merge_by_line(&[]).is_empty());
    }

    #[test]
    fn stepping_wraps_round_both_ways() {
        assert_eq!(step_index(0, 3, true), 1);
        assert_eq!(step_index(2, 3, true), 0);
        assert_eq!(step_index(0, 3, false), 2);
        assert_eq!(step_index(1, 3, false), 0);
        assert_eq!(step_index(0, 1, true), 0);
        assert_eq!(step_index(0, 0, true), 0);
    }

    fn hits(n: usize) -> Vec<Hit> {
        vec![vec![[0.0, 0.0, 1.0, 1.0]]; n]
    }

    #[test]
    fn results_count_and_step_across_pages() {
        let mut r = Results::new("x", 4, 0);
        r.set_page(0, hits(2));
        r.set_page(1, Vec::new());
        r.set_page(2, hits(1));
        r.set_page(3, hits(1));
        assert_eq!(r.count(), 4);
        assert!(!r.pending());
        assert_eq!(r.step(true), Some((0, 0)));
        assert_eq!(r.step(true), Some((0, 1)));
        assert_eq!(r.step(true), Some((2, 0)));
        assert_eq!(r.current_index(), Some(2));
        assert_eq!(r.step(true), Some((3, 0)));
        // Wraps round to the first match, and back again.
        assert_eq!(r.step(true), Some((0, 0)));
        assert_eq!(r.step(false), Some((3, 0)));
        assert_eq!(r.current_index(), Some(3));
    }

    #[test]
    fn stepping_without_a_current_match_starts_at_the_first_page_searched() {
        let mut r = Results::new("x", 4, 2);
        for p in 0..4 {
            r.set_page(p, hits(1));
        }
        assert_eq!(r.clone().step(true), Some((2, 0)));
        assert_eq!(r.step(false), Some((1, 0)));
        let mut empty = Results::new("x", 2, 0);
        empty.set_page(0, Vec::new());
        assert_eq!(empty.step(true), None);
    }

    #[test]
    fn pages_are_searched_from_the_first_page_round() {
        let mut r = Results::new("x", 5, 3);
        assert_eq!(r.wanted(), vec![3, 4, 0, 1, 2]);
        r.set_page(4, Vec::new());
        assert_eq!(r.wanted(), vec![3, 0, 1, 2]);
    }

    #[test]
    fn the_first_match_is_picked_once_the_pages_before_it_are_known() {
        let mut r = Results::new("x", 5, 1);
        r.set_page(3, hits(2));
        // Page 1 and 2 are not searched yet: one of them could hold an earlier match.
        assert_eq!(r.pick_first(), None);
        r.set_page(1, Vec::new());
        r.set_page(2, Vec::new());
        assert_eq!(r.pick_first(), Some((3, 0)));
        // Only once.
        assert_eq!(r.pick_first(), None);
    }

    #[test]
    fn the_first_match_wraps_round_to_the_start() {
        let mut r = Results::new("x", 3, 1);
        r.set_page(1, Vec::new());
        r.set_page(2, Vec::new());
        assert_eq!(r.pick_first(), None);
        r.set_page(0, hits(1));
        assert_eq!(r.pick_first(), Some((0, 0)));
    }

    #[test]
    fn an_edited_page_keeps_the_current_match_where_it_can() {
        let mut r = Results::new("x", 2, 0);
        r.set_page(0, hits(3));
        r.set_page(1, hits(1));
        r.step(true);
        r.step(true);
        r.step(true);
        assert_eq!(r.current(), Some((0, 2)));
        r.forget(0);
        assert_eq!(r.count(), 1);
        assert!(r.pending());
        r.set_page(0, hits(2));
        assert_eq!(r.current(), Some((0, 1)));
        r.forget(0);
        r.set_page(0, Vec::new());
        assert_eq!(r.current(), None);
        // Stepping was done, so nothing is picked by itself.
        assert_eq!(r.pick_first(), None);
        r.forget_all();
        assert_eq!(r.count(), 0);
        assert_eq!(r.wanted(), vec![0, 1]);
    }

    fn item(title: &str, page: Option<usize>, children: Vec<OutlineItem>) -> OutlineItem {
        OutlineItem {
            title: title.to_owned(),
            page,
            view: pdfcraft_render::DestView::Top,
            action: None,
            children,
            open: false,
            color: None,
            italic: false,
            bold: false,
        }
    }

    fn entry(depth: usize, title: &str, page: usize) -> OutlineEntry {
        OutlineEntry {
            depth,
            title: title.to_owned(),
            page,
        }
    }

    #[test]
    fn the_outline_is_flattened_in_reading_order_with_depths() {
        let outline = vec![
            item(
                "1. Intro",
                Some(0),
                vec![item("1.1 Scope", Some(1), vec![item("a", Some(1), vec![])])],
            ),
            item("2.  Two\nlines ", Some(3), vec![]),
        ];
        assert_eq!(
            flatten_outline(&outline, 10),
            vec![
                entry(0, "1. Intro", 0),
                entry(1, "1.1 Scope", 1),
                entry(2, "a", 1),
                entry(0, "2. Two lines", 3),
            ]
        );
    }

    #[test]
    fn outline_entries_without_a_page_are_left_out_and_their_children_move_up() {
        let outline = vec![
            item("web link", None, vec![item("child", Some(2), vec![])]),
            item("past the end", Some(10), vec![]),
            item("kept", Some(4), vec![]),
        ];
        assert_eq!(
            flatten_outline(&outline, 10),
            vec![entry(0, "child", 2), entry(0, "kept", 4)]
        );
        assert!(flatten_outline(&[], 10).is_empty());
    }
    #[test]
    fn matches_follow_their_pages_when_pages_are_deleted_or_added() {
        use crate::pagemap::PageMap;
        let mut r = Results::new("x", 4, 0);
        r.set_page(0, hits(1));
        r.set_page(1, hits(2));
        r.set_page(2, Vec::new());
        r.set_page(3, hits(3));
        r.step(true);
        r.step(true);
        // The current match is the first of page 1; then page 1 is deleted.
        assert_eq!(r.current(), Some((1, 0)));
        let mut gone = r.clone();
        gone.remap(&PageMap::delete(4, &[1]));
        assert_eq!(gone.count(), 4);
        assert_eq!(gone.current(), None);
        assert_eq!(gone.hits(2).map(<[_]>::len), Some(3));
        assert!(!gone.pending());
        // A page was added at the front: the others keep their matches and move down.
        r.remap(&PageMap::insert(4, 0, 1));
        assert!(r.pending());
        assert_eq!(r.hits(0), None);
        assert_eq!(r.hits(2).map(<[_]>::len), Some(2));
        assert_eq!(r.current(), Some((2, 0)));
        assert_eq!(r.count(), 6);
    }
}
