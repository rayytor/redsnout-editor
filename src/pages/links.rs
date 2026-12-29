//! Links on the page: following the ones a document has, and putting one over the selected
//! text. A plain click on text places the cursor, as in any editor, so a link over text is
//! followed with Ctrl+click; a link with no text under it, or in a document that may not be
//! changed, is followed with a plain click.

use adw::prelude::*;
use pdfcraft_engine::{Edit, LinkAction, LinkItem, LinkStyle};

use super::{GAP, PX_PER_POINT, PageView, ViewMap, ViewMode, on_box};
use crate::links::covers;

/// A link already on the page: its page, its number among the page's annotations, and where
/// it goes.
type Found = (usize, usize, LinkAction);

impl PageView {
    /// The link at (px, py) points of page `index`.
    fn link_at(&self, index: usize, px: f64, py: f64) -> Option<LinkItem> {
        let guard = self.doc.borrow();
        let doc = guard.as_ref()?;
        let d = doc.session.get(doc.id)?;
        let [x, y] = d.measurement_to_user(index, [px, py]).ok()?;
        d.links()
            .iter()
            .rev()
            .find(|l| l.page == index && on_box(l.rect, x, y))
            .cloned()
    }

    /// Whether a click at (px, py) of page `index` would put the cursor into text.
    fn text_at(&self, index: usize, px: f64, py: f64) -> bool {
        let mut guard = self.doc.borrow_mut();
        let Some(doc) = guard.as_mut() else {
            return false;
        };
        let Some(d) = doc.session.get(doc.id) else {
            return false;
        };
        let (true, Ok([x, y])) = (
            d.allows_modification(),
            d.measurement_to_user(index, [px, py]),
        ) else {
            return false;
        };
        let Some(page) = doc.pages.get_mut(index) else {
            return false;
        };
        let boxes = page
            .boxes
            .get_or_insert_with(|| d.text_blocks(index).iter().map(|b| b.rect).collect());
        boxes.iter().any(|&rect| on_box(rect, x, y))
    }

    /// The link a press at (x, y) on page `index` means to follow, and whether it needs Ctrl.
    fn followable(&self, index: usize, px: f64, py: f64) -> Option<(LinkItem, bool)> {
        if self.object_mode() || self.add_text_mode.get() {
            return None;
        }
        let link = self.link_at(index, px, py)?;
        Some((link, self.text_at(index, px, py)))
    }

    /// A press at (x, y), in the page's own pixels: whether it is on a link to follow. The
    /// link is followed when the press ends, unless it became a drag.
    pub(super) fn press_link(&self, index: usize, x: f64, y: f64, ctrl: bool) -> bool {
        self.link_due.take();
        // A shape is drawn where the press is, over a link too.
        if self.shape_tool().is_some() {
            return false;
        }
        let Some((_, px, py)) = self.page_point(index, x, y) else {
            return false;
        };
        match self.followable(index, px, py) {
            Some((link, on_text)) if ctrl || !on_text => {
                self.link_due.replace(Some(link));
                true
            }
            _ => false,
        }
    }

    /// The pointer is at (px, py) on page `index`: over a link it is a hand, and a note says
    /// where the link goes. Gives whether it is over one.
    pub(super) fn hover_link(
        &self,
        overlay: &gtk::Overlay,
        index: usize,
        px: f64,
        py: f64,
    ) -> bool {
        let note = self.followable(index, px, py).map(|(link, on_text)| {
            let how = if on_text { "Ctrl+click" } else { "Click" };
            match link.action {
                LinkAction::Page { page, .. } => format!("{how} to go to page {}", page + 1),
                LinkAction::Uri(address) => format!("{how} to open {address}"),
                LinkAction::Other(_) => "A link Redsnout Editor can't follow".to_owned(),
            }
        });
        if overlay.tooltip_text().as_deref() != note.as_deref() {
            overlay.set_tooltip_text(note.as_deref());
        }
        if note.is_some() && overlay.cursor().and_then(|c| c.name()).as_deref() != Some("pointer") {
            overlay.set_cursor_from_name(Some("pointer"));
        }
        note.is_some()
    }

    /// Goes where the link pressed on leads; a web address only after asking.
    pub(super) fn follow_pressed_link(&self) {
        let Some(link) = self.link_due.take() else {
            return;
        };
        match link.action {
            LinkAction::Page { page, .. } => {
                self.stop_editing();
                self.clear_picture();
                self.go_to_place(page, link.place);
                self.changed();
            }
            LinkAction::Uri(address) => match pdfcraft_engine::links::document_url(&address) {
                Ok(address) => crate::links::ask_to_open(&self.scroller, address),
                Err(why) => self.report(&format!("This link can't be opened: {why}")),
            },
            LinkAction::Other(_) => {
                self.report("Redsnout Editor can't follow this kind of link yet");
            }
        }
    }

    /// Goes to page `page`, to the place `[left, top]` on it (as the file writes it) where one is
    /// given: that is then at the top of the window, or in sight when the page is wider than it.
    fn go_to_place(&self, page: usize, place: [Option<f64>; 2]) {
        self.go_to_page(page);
        let found = {
            let guard = self.doc.borrow();
            guard.as_ref().and_then(|doc| {
                let map = ViewMap::of(doc.session.get(doc.id)?, page)?;
                let p = doc.pages.get(page)?;
                Some((p.top, shown_place(&map, place, [p.width_pt, p.height_pt])?))
            })
        };
        let Some((page_top, [x, y])) = found else {
            return;
        };
        let across = self.scroller.hadjustment();
        if self.mode.get() == ViewMode::Scroll && across.upper() <= across.page_size() {
            let per_point = PX_PER_POINT * self.factor.get();
            self.scroll_to(page_top + y * per_point - f64::from(GAP));
            self.request_pages();
            self.tell_view();
        } else {
            self.reveal_area(page, [x, y, x + 1.0, y + 12.0]);
        }
    }

    /// The boxes of the selected text, a box for each of its lines, with their pages, in
    /// points (y down).
    fn selection_boxes(&self) -> Result<Vec<(usize, [f64; 4])>, String> {
        self.flush_draft();
        let wait = || "The text is still being laid out. Try again in a moment".to_owned();
        let none = || "Select the text to link first".to_owned();
        if let Some(e) = self.edit.borrow().as_ref() {
            let range = e.draft.selection().ok_or_else(none)?;
            let placement = e
                .placement
                .as_ref()
                .filter(|_| e.text_current && e.draft.same_content(&e.good))
                .ok_or_else(wait)?;
            return Ok(placement
                .boxes(&e.draft, range)
                .into_iter()
                .map(|b| (e.page, b))
                .collect());
        }
        let span = self.span.borrow();
        let span = span.as_ref().filter(|s| !s.is_empty()).ok_or_else(none)?;
        if !span.needs_letters().is_empty() {
            return Err(wait());
        }
        Ok(span
            .pages()
            .into_iter()
            .flat_map(|page| span.text_boxes(page).into_iter().map(move |b| (page, b)))
            .collect())
    }

    /// The links that lie over any of `boxes` (see `selection_boxes`).
    fn links_over(&self, boxes: &[(usize, [f64; 4])]) -> Vec<Found> {
        let guard = self.doc.borrow();
        let Some(d) = guard.as_ref().and_then(|doc| doc.session.get(doc.id)) else {
            return Vec::new();
        };
        d.links()
            .iter()
            .filter(|l| {
                // Compared as shown: lines of a turned page run the other way in the file.
                ViewMap::of(d, l.page).is_some_and(|map| {
                    let link = map.rect(l.rect);
                    boxes
                        .iter()
                        .any(|&(page, text)| page == l.page && covers(link, text))
                })
            })
            .map(|l| (l.page, l.index, l.action.clone()))
            .collect()
    }

    /// For the link dialog: where the selected text's link goes, when it has one. The error
    /// says why no link can be put there now.
    pub fn selection_link(&self) -> Result<Option<LinkAction>, String> {
        let boxes = self.selection_boxes()?;
        Ok(self.links_over(&boxes).into_iter().next().map(|l| l.2))
    }

    /// Puts a link to `action` over the selected text, in place of any it has; with `None`
    /// takes its links away. One undo step; the text stays selected.
    pub fn set_link(&self, action: Option<LinkAction>) {
        let boxes = match self.selection_boxes() {
            Ok(boxes) => boxes,
            Err(why) => {
                self.report(&why);
                return;
            }
        };
        let mut old = self.links_over(&boxes);
        if action.is_none() && old.is_empty() {
            self.report("The selected text has no link");
            return;
        }
        // Taken away from the last: the numbers of those before it stay as they are.
        old.sort_by_key(|&(page, index, _)| std::cmp::Reverse((page, index)));
        let mut pages: Vec<usize> = old.iter().map(|l| l.0).collect();
        let mut edits: Vec<Edit> = old
            .into_iter()
            .map(|(page, index, _)| Edit::DeleteLink { page, index })
            .collect();
        let label = if let Some(action) = action {
            for &(page, b) in &boxes {
                let Some(rect) = self.user_rect(page, b) else {
                    continue;
                };
                pages.push(page);
                edits.push(Edit::AddLink {
                    page,
                    rect,
                    action: action.clone(),
                    style: LinkStyle::default(),
                });
            }
            "Add link"
        } else {
            "Remove link"
        };
        pages.sort_unstable();
        pages.dedup();
        let edit = match edits.len() {
            0 => {
                self.report("Select the text to link first");
                return;
            }
            1 => edits.remove(0),
            _ => Edit::Batch {
                label: label.into(),
                edits,
            },
        };

        // The typing ends first: its next draft would take the place of this step.
        let typed = self.edit.borrow().as_ref().and_then(|e| {
            let range = e.draft.selection()?;
            Some((e.page, e.block, range))
        });
        let kept = self.kept_span();
        self.stop_editing();
        self.apply_pictures_edit(&pages, edit);
        if let Some((page, block, range)) = typed {
            let place = crate::span::Place {
                page,
                block,
                at: range.end,
            };
            self.edit_block_at(place, Vec::new(), None);
            if let Some(e) = self.edit.borrow_mut().as_mut() {
                e.draft.put_caret(range.end, Some(range.start));
                e.good.put_caret(range.end, Some(range.start));
            }
            self.changed();
        } else {
            self.restore_span(kept);
        }
    }
}

/// The place `[left, top]` of a page `size` points large, given as the file writes it, in points
/// from the top left corner of the page as shown. `None` without a top: then it is the whole page.
fn shown_place(map: &ViewMap, place: [Option<f64>; 2], size: [f64; 2]) -> Option<[f64; 2]> {
    let [x, y] = map.point([place[0].unwrap_or(0.0), place[1]?]);
    Some([x.clamp(0.0, size[0]), y.clamp(0.0, size[1])])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_leads_to_its_place_on_the_page() {
        // A page 600 by 800, whose lower left corner is at (10, 20) in the file.
        let map = ViewMap {
            origin: [-10.0, 820.0],
            x: [1.0, 0.0],
            y: [0.0, -1.0],
        };
        let at = |place| shown_place(&map, place, [600.0, 800.0]);
        assert_eq!(at([Some(82.0), Some(520.0)]), Some([72.0, 300.0]));
        assert_eq!(at([None, Some(520.0)]), Some([0.0, 300.0]));
        assert_eq!(at([Some(82.0), None]), None);
        assert_eq!(at([None, Some(5000.0)]), Some([0.0, 0.0]), "past the edge");
    }
}
