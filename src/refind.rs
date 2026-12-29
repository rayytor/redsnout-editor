//! Finding the typed text again after the engine moved it between pages.
//!
//! What was typed as one text (a new document is one until it is left) is, once on the page, a
//! paragraph for each of its lines, and an overflow may have put some of them, or part of one, on
//! the next page. The text is followed through them letter by letter; spaces and line breaks
//! don't count, as the page does not keep them all.

use crate::span::Place;

/// A paragraph of a page: its number there, its text and its top in points, y down.
pub struct Found {
    pub block: usize,
    pub text: String,
    pub top: f64,
}

/// Where a cursor goes: a place in a paragraph, and what was typed before the cursor that the
/// page does not hold (the spaces and empty lines at the end of the text), to be typed again.
#[derive(Debug, PartialEq)]
pub struct Spot {
    pub place: Place,
    pub again: String,
}

fn letters(text: &str) -> Vec<char> {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Finds the place of byte `cursor` of `text` among the paragraphs of `pages` (in order; the text
/// began on page `home`, about `near` points from its top). `None` when the text is not there.
pub fn find(
    pages: &[(usize, Vec<Found>)],
    home: usize,
    near: f64,
    text: &str,
    cursor: usize,
) -> Option<Spot> {
    // A line break typed inside a paragraph (U+2028) is read back from the page as a `\n`.
    let cursor = cursor.checked_sub(text.get(..cursor)?.matches('\u{2028}').count() * 2)?;
    let text = &text.replace('\u{2028}', "\n");
    let wanted = letters(text);
    if wanted.is_empty() {
        return None;
    }
    let before = text.get(..cursor)?;
    // The spaces and breaks between the cursor and the letter before it.
    let gap = &before[before.trim_end().len()..];
    let mut count = letters(before).len();
    // On the line of the letter after it: the cursor stands before that one.
    let at_next = text[cursor..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace())
        && (gap.contains('\n') || count == 0);
    if at_next {
        count += 1;
    }

    // The text's own page first, then the one after it, then the one before.
    let starts = [Some(home), Some(home + 1), home.checked_sub(1)];
    for start in starts.into_iter().flatten() {
        let Some(first) = pages.iter().position(|(page, _)| *page == start) else {
            continue;
        };
        let mut used: Vec<(usize, usize)> = Vec::new();
        let mut spot = None;
        let (mut at, mut done) = (first, 0);
        while done < wanted.len() {
            let rest = &wanted[done..];
            // The longest paragraph the rest of the text goes on with, here or on the next page;
            // of equal ones the nearest to where the text began.
            let next = (at..pages.len().min(at + 2)).find_map(|p| {
                pages[p]
                    .1
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !used.contains(&(p, *i)))
                    .map(|(i, f)| (i, f, letters(&f.text)))
                    .filter(|(_, _, l)| !l.is_empty() && rest.starts_with(l))
                    .max_by(|(_, a, la), (_, b, lb)| {
                        let far = |f: &Found| (f.top - near).abs();
                        la.len().cmp(&lb.len()).then(far(b).total_cmp(&far(a)))
                    })
                    .map(|(i, f, l)| (p, i, f, l.len()))
            });
            let Some((p, i, found, len)) = next else {
                break;
            };
            used.push((p, i));
            at = p;
            if spot.is_none() && count <= done + len {
                spot = Some(spot_in(pages[p].0, found, count - done, at_next, gap));
            }
            done += len;
        }
        if done == wanted.len() {
            return spot;
        }
    }
    None
}

/// The place in paragraph `found` after its `count`th letter and as much of `gap` as it has
/// there; with `at_next`, before that letter.
/// How many paragraphs after the one at `first` of `texts` (a page's paragraphs, in order) hold
/// the rest of `text`, the text typed into that one: a line end typed into a paragraph can make
/// the page read it as two or more. 0 when the one paragraph holds it all, or when the paragraphs
/// after it don't go on with it letter by letter.
pub fn split_into(texts: &[&str], first: usize, text: &str) -> usize {
    let wanted = letters(text);
    let Some(own) = texts.get(first) else {
        return 0;
    };
    let mut got = letters(own);
    if got.len() >= wanted.len() || !wanted.starts_with(&got) {
        return 0;
    }
    let mut more = 0;
    while got.len() < wanted.len() {
        let Some(next) = texts.get(first + more + 1) else {
            return 0;
        };
        got.extend(letters(next));
        more += 1;
        if !wanted.starts_with(&got) {
            return 0;
        }
    }
    more
}

fn spot_in(page: usize, found: &Found, count: usize, at_next: bool, gap: &str) -> Spot {
    let mut ends = found
        .text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .map(|(at, c)| (at, at + c.len_utf8()));
    let place = |at| Place {
        page,
        block: found.block,
        at,
    };
    let Some((start, end)) = count.checked_sub(1).and_then(|n| ends.nth(n)) else {
        return Spot {
            place: place(0),
            again: String::new(),
        };
    };
    if at_next {
        return Spot {
            place: place(start),
            again: String::new(),
        };
    }
    let rest = &found.text[end..];
    if rest.starts_with(gap) {
        return Spot {
            place: place(end + gap.len()),
            again: String::new(),
        };
    }
    Spot {
        place: place(end),
        // In the middle of a paragraph its own spaces stand for the gap.
        again: if rest.trim().is_empty() {
            gap.to_owned()
        } else {
            String::new()
        },
    }
}

#[cfg(test)]
mod split_tests {
    use super::split_into;

    #[test]
    fn a_paragraph_the_page_reads_as_two_is_found_with_the_one_after_it() {
        let page = [
            "- Writing",
            "- Practising, a text aboutxyz",
            "two families by comparing",
            "- Roots",
        ];
        let typed = "- Practising, a text aboutxyz\n \ntwo families by comparing";
        assert_eq!(split_into(&page, 1, typed), 1);
        // One paragraph that holds it all, or text that is not there: none.
        assert_eq!(split_into(&page, 0, "- Writing"), 0);
        assert_eq!(
            split_into(&page, 1, "- Practising, a text aboutxyz two other words"),
            0
        );
        assert_eq!(split_into(&page, 3, "- Roots and more"), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(number: usize, texts: &[&str]) -> (usize, Vec<Found>) {
        let found = texts
            .iter()
            .enumerate()
            .map(|(block, text)| Found {
                block,
                text: (*text).to_owned(),
                top: 72.0 + 30.0 * block as f64,
            })
            .collect();
        (number, found)
    }

    fn spot(page: usize, block: usize, at: usize, again: &str) -> Option<Spot> {
        Some(Spot {
            place: Place { page, block, at },
            again: again.to_owned(),
        })
    }

    #[test]
    fn lines_typed_as_one_text_are_followed_to_the_next_page() {
        let text = "First one.\n\nSecond one.\n\nThird one.";
        let pages = [
            page(0, &["First one.", "Second one."]),
            page(1, &["Third one."]),
        ];
        assert_eq!(find(&pages, 0, 72.0, text, text.len()), spot(1, 0, 10, ""));
        assert_eq!(find(&pages, 0, 72.0, text, 5), spot(0, 0, 5, ""));
        // Right before a line: at its start, not at the end of the line above.
        assert_eq!(find(&pages, 0, 72.0, text, 12), spot(0, 1, 0, ""));
        assert_eq!(find(&pages, 0, 72.0, text, 0), spot(0, 0, 0, ""));
    }

    #[test]
    fn a_line_break_typed_in_a_paragraph_is_found_as_the_page_gives_it_back() {
        // Shift+Enter: U+2028 in the text typed, a `\n` in the paragraph read from the page.
        let text = "Line one\u{2028}line two";
        let pages = [page(0, &["Line one\nline two"])];
        let after = "Line one\u{2028}".len();
        assert_eq!(find(&pages, 0, 72.0, text, after), spot(0, 0, 9, ""));
        assert_eq!(find(&pages, 0, 72.0, text, text.len()), spot(0, 0, 17, ""));
        assert_eq!(find(&pages, 0, 72.0, text, 8), spot(0, 0, 8, ""));
    }

    #[test]
    fn what_the_page_does_not_hold_at_the_end_is_typed_again() {
        let pages = [page(0, &["First one."]), page(1, &["Second one."])];
        for end in ["\n\n", "\n", " "] {
            let text = format!("First one.\n\nSecond one.{end}");
            assert_eq!(
                find(&pages, 0, 72.0, &text, text.len()),
                spot(1, 0, 11, end)
            );
        }
    }

    #[test]
    fn a_paragraph_split_between_pages_keeps_the_cursor_at_its_letter() {
        let text = "one two three four";
        let pages = [
            page(3, &["Above.", "one two"]),
            page(4, &["three four", "Below."]),
        ];
        assert_eq!(find(&pages, 3, 100.0, text, 7), spot(3, 1, 7, ""));
        assert_eq!(find(&pages, 3, 100.0, text, 18), spot(4, 0, 10, ""));
    }

    #[test]
    fn of_two_like_paragraphs_the_nearest_is_taken() {
        let pages = [page(0, &["Same.", "Other.", "Same."])];
        assert_eq!(find(&pages, 0, 130.0, "Same.", 5), spot(0, 2, 5, ""));
        assert_eq!(find(&pages, 0, 70.0, "Same.", 5), spot(0, 0, 5, ""));
    }

    #[test]
    fn a_text_that_moved_to_the_page_before_is_found_and_one_that_is_gone_is_not() {
        let pages = [page(0, &["Here now."]), page(1, &["Other."])];
        assert_eq!(find(&pages, 1, 72.0, "Here now.", 4), spot(0, 0, 4, ""));
        assert_eq!(find(&pages, 1, 72.0, "Gone.", 4), None);
        assert_eq!(find(&pages, 1, 72.0, "Here now. And more.", 4), None);
    }
}
