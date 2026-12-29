//! Where each page went after pages were deleted, moved or added. Pure arithmetic, so it can be
//! tested without a window. Everything that depends on page numbers (the current page, the
//! search results, the thumbnails) is carried over with one of these.

/// For each page of the new document, the page it was in the old one (`None` for a page that is
/// new).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageMap {
    origins: Vec<Option<usize>>,
    old_count: usize,
}

impl PageMap {
    /// The pages `pages` of a `count`-page document are deleted.
    pub fn delete(count: usize, pages: &[usize]) -> Self {
        Self {
            origins: (0..count)
                .filter(|p| !pages.contains(p))
                .map(Some)
                .collect(),
            old_count: count,
        }
    }

    /// The pages `pages` (in their order) are moved so that they start at `to` in the result
    /// (the engine's meaning of a move).
    pub fn move_to(count: usize, pages: &[usize], to: usize) -> Self {
        let mut moving: Vec<usize> = pages.iter().copied().filter(|&p| p < count).collect();
        moving.sort_unstable();
        moving.dedup();
        let mut origins: Vec<Option<usize>> = (0..count)
            .filter(|p| !moving.contains(p))
            .map(Some)
            .collect();
        let at = to.min(origins.len());
        origins.splice(at..at, moving.into_iter().map(Some));
        Self {
            origins,
            old_count: count,
        }
    }

    /// `added` new pages are put in at `at`.
    pub fn insert(count: usize, at: usize, added: usize) -> Self {
        let at = at.min(count);
        let mut origins: Vec<Option<usize>> = (0..count).map(Some).collect();
        origins.splice(at..at, std::iter::repeat_n(None, added));
        Self {
            origins,
            old_count: count,
        }
    }

    /// Every selected page moves one place up or down, a page that is not selected swapping
    /// with the selected run beside it. Pages already at the edge stay. Gives the map, and the
    /// single-page moves (page, place it must start at) that do it, in an order in which each
    /// can be done after the one before.
    pub fn shift(count: usize, selected: &[usize], up: bool) -> (Self, Vec<(usize, usize)>) {
        let is = |p: usize| selected.contains(&p);
        let mut order: Vec<usize> = (0..count).collect();
        let mut moves = Vec::new();
        let mut p = 0;
        while p < count {
            if !is(p) {
                p += 1;
                continue;
            }
            let start = p;
            while p < count && is(p) {
                p += 1;
            }
            let end = p - 1;
            if up && start > 0 {
                // The page above the run goes below it.
                moves.push((start - 1, end));
                let page = order.remove(start - 1);
                order.insert(end, page);
            } else if !up && end + 1 < count {
                // The page below the run goes above it.
                moves.push((end + 1, start));
                let page = order.remove(end + 1);
                order.insert(start, page);
            }
        }
        (
            Self {
                origins: order.into_iter().map(Some).collect(),
                old_count: count,
            },
            moves,
        )
    }

    /// The pages `pages` change places among themselves, the last taking the first one's place;
    /// the others stay.
    pub fn reverse(count: usize, pages: &[usize]) -> Self {
        let mut places: Vec<usize> = pages.iter().copied().filter(|&p| p < count).collect();
        places.sort_unstable();
        places.dedup();
        let mut origins: Vec<Option<usize>> = (0..count).map(Some).collect();
        for (&place, &page) in places.iter().zip(places.iter().rev()) {
            origins[place] = Some(page);
        }
        Self {
            origins,
            old_count: count,
        }
    }

    /// The pages `a` and `b` trade places.
    pub fn swap(count: usize, a: usize, b: usize) -> Self {
        let mut origins: Vec<Option<usize>> = (0..count).map(Some).collect();
        if a < count && b < count {
            origins.swap(a, b);
        }
        Self {
            origins,
            old_count: count,
        }
    }

    /// `added` new pages are woven in: a page there was, a new one, and so on; what is left of
    /// the longer side follows at the end.
    pub fn interleave(count: usize, added: usize) -> Self {
        let mut origins = Vec::with_capacity(count + added);
        for i in 0..count.max(added) {
            if i < count {
                origins.push(Some(i));
            }
            if i < added {
                origins.push(None);
            }
        }
        Self {
            origins,
            old_count: count,
        }
    }

    pub fn old_count(&self) -> usize {
        self.old_count
    }

    pub fn new_count(&self) -> usize {
        self.origins.len()
    }

    /// Whether every page is where it was, and none came or went.
    pub fn is_still(&self) -> bool {
        self.origins.len() == self.old_count
            && self.origins.iter().enumerate().all(|(p, o)| *o == Some(p))
    }

    /// The page `new` of the new document was this page of the old one, if it was there.
    pub fn origin(&self, new: usize) -> Option<usize> {
        self.origins.get(new).copied().flatten()
    }

    /// Where the old page `old` is now, if it still exists.
    pub fn position_of(&self, old: usize) -> Option<usize> {
        self.origins.iter().position(|&o| o == Some(old))
    }

    /// The map that takes the change back.
    pub fn inverse(&self) -> Self {
        Self {
            origins: (0..self.old_count).map(|p| self.position_of(p)).collect(),
            old_count: self.origins.len(),
        }
    }

    /// The page to be on after the change when `old` was the page being read: the same page
    /// where it still exists, else the page that took its place (the last page at the end).
    pub fn follow(&self, old: usize) -> usize {
        let last = self.origins.len().saturating_sub(1);
        if let Some(new) = self.position_of(old) {
            return new;
        }
        // Gone (deleted, or not there before an undo): the first later page that is still
        // there, else the last page that was before it.
        let later = self.origins[..]
            .iter()
            .position(|&o| o.is_some_and(|o| o > old));
        match later {
            Some(new) => new,
            None => last,
        }
    }

    /// Carries a list with an entry per old page over to the new pages: new pages get `None`.
    pub fn carry<T: Clone>(&self, old: &[Option<T>]) -> Vec<Option<T>> {
        self.origins
            .iter()
            .map(|o| o.and_then(|o| old.get(o).cloned().flatten()))
            .collect()
    }

    /// The same change, for when the page count is all that is known: pages keep their place
    /// as far as both documents have them.
    pub fn by_place(old_count: usize, new_count: usize) -> Self {
        Self {
            origins: (0..new_count)
                .map(|p| (p < old_count).then_some(p))
                .collect(),
            old_count,
        }
    }
}

/// The selected pages (sorted, no repeats) that can go one place up or down: none when the
/// first selected page is already first (up) or the last is already last (down) and the
/// selection is one block at the edge. Gives whether something would move.
pub fn can_shift(count: usize, selected: &[usize], up: bool) -> bool {
    !PageMap::shift(count, selected, up).1.is_empty()
}

/// The pages that may be deleted: never all of the document's.
pub fn can_delete(count: usize, selected: &[usize]) -> bool {
    let mut s: Vec<usize> = selected.iter().copied().filter(|&p| p < count).collect();
    s.sort_unstable();
    s.dedup();
    !s.is_empty() && s.len() < count
}

/// Where dropping the pages `dragged` on the row `row` puts them, counted in the document
/// without them (what the engine's move wants): `after` is true for the lower half of the row.
pub fn drop_place(dragged: &[usize], row: usize, after: bool) -> usize {
    let before_row = dragged.iter().filter(|&&d| d < row).count();
    let target = if after { row + 1 } else { row };
    // Dropped on one of the dragged pages themselves: it stays where it is.
    let own = dragged.contains(&row);
    let removed_before = dragged.iter().filter(|&&d| d < target).count();
    if own {
        return row - before_row;
    }
    target - removed_before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins(m: &PageMap) -> Vec<Option<usize>> {
        (0..m.new_count()).map(|p| m.origin(p)).collect()
    }

    #[test]
    fn deleting_pages_closes_the_gap() {
        let m = PageMap::delete(5, &[1, 3]);
        assert_eq!(origins(&m), vec![Some(0), Some(2), Some(4)]);
        assert_eq!(m.position_of(2), Some(1));
        assert_eq!(m.position_of(1), None);
        assert_eq!(m.new_count(), 3);
        assert_eq!(m.old_count(), 5);
    }

    #[test]
    fn a_change_that_leaves_every_page_in_place_is_still() {
        assert!(PageMap::by_place(4, 4).is_still());
        assert!(!PageMap::by_place(4, 5).is_still());
        assert!(!PageMap::delete(4, &[3]).is_still());
        assert!(!PageMap::insert(4, 4, 1).is_still());
        assert!(!PageMap::move_to(4, &[0], 1).is_still());
        assert!(PageMap::move_to(4, &[1], 1).is_still());
    }

    #[test]
    fn the_page_being_read_stays_on_its_content_or_the_next_page() {
        let m = PageMap::delete(10, &[1]);
        assert_eq!(m.follow(0), 0);
        // Page 3 (index 2) is now index 1.
        assert_eq!(m.follow(2), 1);
        // The deleted page itself: the page that took its place.
        assert_eq!(m.follow(1), 1);
        // Deleting the last page: the new last page.
        let m = PageMap::delete(4, &[3]);
        assert_eq!(m.follow(3), 2);
        // Deleting the whole tail.
        let m = PageMap::delete(6, &[4, 5]);
        assert_eq!(m.follow(5), 3);
    }

    #[test]
    fn moving_pages_to_a_place_keeps_their_order() {
        // Page 0 to the place after two others.
        let m = PageMap::move_to(5, &[0], 2);
        assert_eq!(
            origins(&m),
            vec![Some(1), Some(2), Some(0), Some(3), Some(4)]
        );
        // Several pages gather at the place, in their order.
        let m = PageMap::move_to(6, &[4, 1], 0);
        assert_eq!(
            origins(&m),
            vec![Some(1), Some(4), Some(0), Some(2), Some(3), Some(5)]
        );
        // A place past the end is the end.
        let m = PageMap::move_to(3, &[0], 99);
        assert_eq!(origins(&m), vec![Some(1), Some(2), Some(0)]);
    }

    #[test]
    fn reversing_pages_turns_their_order_round_and_leaves_the_others() {
        let all = PageMap::reverse(4, &[0, 1, 2, 3]);
        assert_eq!(origins(&all), vec![Some(3), Some(2), Some(1), Some(0)]);
        // Only the named pages trade places, also when they are not beside each other.
        let some = PageMap::reverse(6, &[4, 1, 2, 1]);
        assert_eq!(
            origins(&some),
            vec![Some(0), Some(4), Some(2), Some(3), Some(1), Some(5)]
        );
        assert_eq!(some.follow(4), 1);
        assert_eq!(some.inverse(), some);
    }

    #[test]
    fn swapping_two_pages_moves_only_those() {
        let m = PageMap::swap(5, 4, 1);
        assert_eq!(
            origins(&m),
            vec![Some(0), Some(4), Some(2), Some(3), Some(1)]
        );
        assert_eq!(m.follow(1), 4);
        assert_eq!(m.inverse(), m);
    }

    #[test]
    fn interleaving_puts_a_new_page_after_each_old_one() {
        let same = PageMap::interleave(3, 3);
        assert_eq!(
            origins(&same),
            vec![Some(0), None, Some(1), None, Some(2), None]
        );
        assert_eq!(same.follow(2), 4);
        // The longer side's pages that are left come at the end.
        assert_eq!(
            origins(&PageMap::interleave(4, 2)),
            vec![Some(0), None, Some(1), None, Some(2), Some(3)]
        );
        assert_eq!(
            origins(&PageMap::interleave(2, 4)),
            vec![Some(0), None, Some(1), None, None, None]
        );
        // Undone, every old page is where it was.
        assert_eq!(origins(&same.inverse()), vec![Some(0), Some(2), Some(4)]);
    }

    #[test]
    fn replacing_pages_leaves_every_page_where_it_is() {
        // The replaced pages keep their place, so reading place and selection stay.
        let m = PageMap::by_place(4, 4);
        assert_eq!(origins(&m), vec![Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(m.follow(2), 2);
        assert_eq!(m.inverse(), m);
    }

    #[test]
    fn inserting_pages_gives_new_pages_no_origin() {
        let m = PageMap::insert(3, 1, 2);
        assert_eq!(origins(&m), vec![Some(0), None, None, Some(1), Some(2)]);
        assert_eq!(m.follow(1), 3);
        assert_eq!(m.follow(0), 0);
        let end = PageMap::insert(2, 2, 1);
        assert_eq!(origins(&end), vec![Some(0), Some(1), None]);
        // Past the end is the end.
        assert_eq!(PageMap::insert(2, 9, 1), end);
    }

    #[test]
    fn the_inverse_takes_the_change_back() {
        let m = PageMap::delete(5, &[1, 3]);
        let back = m.inverse();
        assert_eq!(back.new_count(), 5);
        assert_eq!(origins(&back), vec![Some(0), None, Some(1), None, Some(2)]);
        let m = PageMap::move_to(5, &[0], 2);
        let back = m.inverse();
        assert_eq!(
            origins(&back),
            vec![Some(2), Some(0), Some(1), Some(3), Some(4)]
        );
        let m = PageMap::insert(3, 1, 2);
        assert_eq!(origins(&m.inverse()), vec![Some(0), Some(3), Some(4)]);
        // Undoing an insert: the page that was read stays, an inserted page being read goes
        // to the next page that is still there.
        assert_eq!(m.inverse().follow(3), 1);
        assert_eq!(m.inverse().follow(1), 1);
    }

    #[test]
    fn lists_per_page_are_carried_over() {
        let m = PageMap::delete(4, &[1]);
        let old = vec![Some('a'), Some('b'), None, Some('d')];
        assert_eq!(m.carry(&old), vec![Some('a'), None, Some('d')]);
        let m = PageMap::insert(2, 1, 1);
        assert_eq!(m.carry(&[Some(1), Some(2)]), vec![Some(1), None, Some(2)]);
    }

    #[test]
    fn shifting_one_page_swaps_it_with_its_neighbour() {
        let (m, moves) = PageMap::shift(4, &[1], true);
        assert_eq!(origins(&m), vec![Some(1), Some(0), Some(2), Some(3)]);
        assert_eq!(moves, vec![(0, 1)]);
        let (m, moves) = PageMap::shift(4, &[1], false);
        assert_eq!(origins(&m), vec![Some(0), Some(2), Some(1), Some(3)]);
        assert_eq!(moves, vec![(2, 1)]);
    }

    #[test]
    fn shifting_a_block_moves_the_page_beside_it_over_the_block() {
        let (m, _) = PageMap::shift(6, &[2, 3], true);
        assert_eq!(
            origins(&m),
            vec![Some(0), Some(2), Some(3), Some(1), Some(4), Some(5)]
        );
        let (m, _) = PageMap::shift(6, &[2, 3], false);
        assert_eq!(
            origins(&m),
            vec![Some(0), Some(1), Some(4), Some(2), Some(3), Some(5)]
        );
    }

    #[test]
    fn shifting_separate_pages_moves_each_one() {
        let (m, moves) = PageMap::shift(6, &[1, 4], true);
        assert_eq!(
            origins(&m),
            vec![Some(1), Some(0), Some(2), Some(4), Some(3), Some(5)]
        );
        assert_eq!(moves.len(), 2);
        let (m, _) = PageMap::shift(6, &[1, 4], false);
        assert_eq!(
            origins(&m),
            vec![Some(0), Some(2), Some(1), Some(3), Some(5), Some(4)]
        );
    }

    #[test]
    fn the_moves_of_a_shift_do_what_the_map_says() {
        // Replays the single-page moves the way the engine does and compares.
        for (count, selected, up) in [
            (6usize, vec![1usize, 4], true),
            (6, vec![0, 1, 4], true),
            (6, vec![0, 1, 4], false),
            (7, vec![2, 3, 5, 6], false),
            (7, vec![2, 3, 5, 6], true),
        ] {
            let (map, moves) = PageMap::shift(count, &selected, up);
            let mut order: Vec<usize> = (0..count).collect();
            for (page, to) in moves {
                let m = PageMap::move_to(order.len(), &[page], to);
                order = (0..order.len())
                    .map(|n| order[m.origin(n).unwrap()])
                    .collect();
            }
            let want: Vec<usize> = (0..count).map(|n| map.origin(n).unwrap()).collect();
            assert_eq!(order, want, "{selected:?} up={up}");
        }
    }

    #[test]
    fn pages_at_the_edge_cannot_shift_out() {
        assert!(!can_shift(4, &[0], true));
        assert!(can_shift(4, &[0], false));
        assert!(!can_shift(4, &[3], false));
        assert!(!can_shift(4, &[0, 1, 2, 3], true));
        assert!(!can_shift(4, &[0, 1, 2, 3], false));
        assert!(can_shift(4, &[0, 2], true));
        assert!(!can_shift(4, &[], true));
    }

    #[test]
    fn not_every_page_may_be_deleted() {
        assert!(can_delete(3, &[1]));
        assert!(can_delete(3, &[0, 2]));
        assert!(!can_delete(3, &[0, 1, 2]));
        assert!(!can_delete(3, &[2, 1, 0, 1]));
        assert!(!can_delete(1, &[0]));
        assert!(!can_delete(3, &[]));
    }

    #[test]
    fn dropping_pages_on_a_row_gives_the_place_in_the_document_without_them() {
        // Page 0 dropped above row 3: without page 0, rows 1 and 2 come before it.
        assert_eq!(drop_place(&[0], 3, false), 2);
        // Dropped below row 3: one further.
        assert_eq!(drop_place(&[0], 3, true), 3);
        // Page 4 dropped above row 1.
        assert_eq!(drop_place(&[4], 1, false), 1);
        // On itself: stays.
        assert_eq!(drop_place(&[2], 2, false), 2);
        assert_eq!(drop_place(&[2], 2, true), 2);
        // Several pages, dropped above row 5: the ones above it leave room.
        assert_eq!(drop_place(&[1, 2], 5, false), 3);
    }
}
