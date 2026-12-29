//! Pictures on a page: where a new one goes, which one a click hits, and how a dragged corner
//! resizes one. Boxes are `[x0, y0, x1, y1]` in the page's points as it is shown, y counted
//! downwards from the top edge. Nothing here knows about GTK or the engine.

/// A box: left, top, right, bottom.
pub type Rect = [f64; 4];

/// A new picture is at most this share of the page's width.
const MAX_WIDTH_SHARE: f64 = 0.5;
/// ... and at most this share of the page's height, so a very tall picture still fits.
const MAX_HEIGHT_SHARE: f64 = 0.8;
/// A picture covering more than this share of the page is a background: a click on it does not
/// select it, only a double click does.
const BACKGROUND_SHARE: f64 = 0.8;
/// A group whose frame is more than this share of the page has to paint this share of its frame to
/// be picked.
const LOOSE_SHARE: f64 = 0.5;
/// The smallest a picture's shorter side can be dragged down to, in points (a third of an
/// inch): at 8 points a corner dragged past the opposite one left a dot of the picture.
pub const MIN_SIZE: f64 = 24.0;
/// How far outside a picture's box a click still hits it, in points.
const HIT_SLACK: f64 = 1.0;

/// One of a picture's four corners, as shown (y down).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    /// The corner across the box.
    pub fn opposite(self) -> Corner {
        match self {
            Corner::TopLeft => Corner::BottomRight,
            Corner::TopRight => Corner::BottomLeft,
            Corner::BottomLeft => Corner::TopRight,
            Corner::BottomRight => Corner::TopLeft,
        }
    }

    /// The pointer's name for dragging this corner.
    pub fn cursor(self) -> &'static str {
        match self {
            Corner::TopLeft | Corner::BottomRight => "nwse-resize",
            Corner::TopRight | Corner::BottomLeft => "nesw-resize",
        }
    }
}

/// The point of `rect` at `corner`.
pub fn corner_point(rect: Rect, corner: Corner) -> (f64, f64) {
    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => rect[0],
        _ => rect[2],
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => rect[1],
        _ => rect[3],
    };
    (x, y)
}

/// The box with its corners in order (left < right, top < bottom).
pub fn normalized(rect: Rect) -> Rect {
    [
        rect[0].min(rect[2]),
        rect[1].min(rect[3]),
        rect[0].max(rect[2]),
        rect[1].max(rect[3]),
    ]
}

/// Whether `point` is inside `rect` (or within a point of it).
pub fn contains(rect: Rect, point: (f64, f64)) -> bool {
    let r = normalized(rect);
    point.0 >= r[0] - HIT_SLACK
        && point.0 <= r[2] + HIT_SLACK
        && point.1 >= r[1] - HIT_SLACK
        && point.1 <= r[3] + HIT_SLACK
}

/// Where a new picture goes: `natural` points big (one pixel is one point), on a page of `page`
/// points, centred in `visible` (the part of the page that is on screen). It keeps its shape
/// and is shrunk to at most half the page's width and four fifths of its height. It stays
/// inside the page.
pub fn placement(natural: (f64, f64), page: (f64, f64), visible: Rect) -> Rect {
    let (w, h) = (natural.0.max(1.0), natural.1.max(1.0));
    let k = (page.0 * MAX_WIDTH_SHARE / w)
        .min(page.1 * MAX_HEIGHT_SHARE / h)
        .min(1.0);
    let (w, h) = (w * k, h * k);
    let v = normalized(visible);
    let (cx, cy) = ((v[0] + v[2]) / 2.0, (v[1] + v[3]) / 2.0);
    let x0 = (cx - w / 2.0).clamp(0.0, (page.0 - w).max(0.0));
    let y0 = (cy - h / 2.0).clamp(0.0, (page.1 - h).max(0.0));
    [x0, y0, x0 + w, y0 + h]
}

/// Whether a picture of box `rect` is a page background: it covers more than four fifths of the
/// page's area.
pub fn is_background(rect: Rect, page: (f64, f64)) -> bool {
    let r = normalized(rect);
    let area = (r[2] - r[0]) * (r[3] - r[1]);
    page.0 > 0.0 && page.1 > 0.0 && area > page.0 * page.1 * BACKGROUND_SHARE
}

/// The frame of a group of artwork whose visible parts have the boxes `parts`, on a page of
/// `page` points: the box around them. `None` when it is not to be picked: it shows nothing, or
/// its parts are far apart (a page's header and its number drawn as one group), so that the frame
/// would take in most of the page with hardly anything of it in the group.
pub fn group_frame(parts: &[Rect], page: (f64, f64)) -> Option<Rect> {
    let area = |r: &Rect| (r[2] - r[0]) * (r[3] - r[1]);
    let mut frame = parts.iter().copied().map(normalized).reduce(|a, b| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    })?;
    // Overlapping parts count twice: the sum is only a guess, and never too small.
    let painted: f64 = parts.iter().map(|p| area(&normalized(*p))).sum();
    if area(&frame) > page.0 * page.1 * LOOSE_SHARE && painted < area(&frame) * LOOSE_SHARE {
        return None;
    }
    // A hairline has no height, and a box without one can't be resized.
    for (low, high) in [(0, 2), (1, 3)] {
        let short = 1.0 - (frame[high] - frame[low]);
        if short > 0.0 {
            frame[low] -= short / 2.0;
            frame[high] += short / 2.0;
        }
    }
    Some(frame)
}

/// The free part of the text area `area` for text that starts near `y`: the pictures `taken`
/// part it into strips as wide as the area, and the nearest one at least `least` high is meant
/// (beside a picture, as near to both, the one under it). All of `area` when none is high enough.
pub fn free_room(area: Rect, taken: &[Rect], y: f64, least: f64) -> Rect {
    let mut across: Vec<&Rect> = taken
        .iter()
        .filter(|r| r[0] < area[2] && r[2] > area[0])
        .collect();
    across.sort_by(|a, b| a[1].total_cmp(&b[1]));
    let mut strips = Vec::new();
    let mut top = area[1];
    for r in across {
        strips.push([area[0], top, area[2], r[1].min(area[3])]);
        top = top.max(r[3]);
    }
    strips.push([area[0], top, area[2], area[3]]);
    let away = |s: &Rect| (s[1] - y).max(y - s[3]).max(0.0);
    strips
        .into_iter()
        .rev()
        .filter(|s| s[3] - s[1] >= least)
        .min_by(|a, b| away(a).total_cmp(&away(b)))
        .unwrap_or(area)
}

/// The topmost of `candidates` (listed bottom first) whose box holds `point`.
pub fn pick<T: Copy>(candidates: &[(T, Rect)], point: (f64, f64)) -> Option<(T, Rect)> {
    candidates
        .iter()
        .rev()
        .find(|(_, rect)| contains(*rect, point))
        .copied()
}

/// The corner whose handle (a square `radius` points around the corner) holds `point`.
pub fn handle_at(rect: Rect, point: (f64, f64), radius: f64) -> Option<Corner> {
    let r = normalized(rect);
    Corner::ALL.into_iter().find(|&c| {
        let (x, y) = corner_point(r, c);
        (point.0 - x).abs() <= radius && (point.1 - y).abs() <= radius
    })
}

/// `rect` moved by (`dx`, `dy`).
pub fn translate(rect: Rect, dx: f64, dy: f64) -> Rect {
    [rect[0] + dx, rect[1] + dy, rect[2] + dx, rect[3] + dy]
}

/// `rect` with `corner` dragged to `pointer`: the opposite corner stays, the shape stays, and
/// the picture is as large as the pointer asks on its farther side, but not narrower than
/// [`MIN_SIZE`].
pub fn resize(rect: Rect, corner: Corner, pointer: (f64, f64)) -> Rect {
    let r = normalized(rect);
    let (w0, h0) = ((r[2] - r[0]).max(1e-6), (r[3] - r[1]).max(1e-6));
    let least = least_side(r);
    let (fx, fy) = corner_point(r, corner.opposite());
    let (cx, cy) = corner_point(r, corner);
    // Which way the dragged corner lies from the fixed one.
    let sx = if cx >= fx { 1.0 } else { -1.0 };
    let sy = if cy >= fy { 1.0 } else { -1.0 };
    let (dx, dy) = ((pointer.0 - fx) * sx, (pointer.1 - fy) * sy);
    let min_w = least.max(least * w0 / h0);
    let w = dx.max(dy * w0 / h0).max(min_w);
    let h = w * h0 / w0;
    normalized([fx, fy, fx + sx * w, fy + sy * h])
}

/// The least a side of `rect` can be resized to: [`MIN_SIZE`], or the shorter side of a picture
/// that is smaller than that already (a small picture does not grow when it is resized).
pub fn least_side(rect: Rect) -> f64 {
    let r = normalized(rect);
    MIN_SIZE.min((r[2] - r[0]).min(r[3] - r[1])).max(1.0)
}

/// The box `inner` (width, height) takes when made as large as it can be inside `frame`
/// without changing its shape, in the middle of `frame`.
pub fn fit_inside(frame: Rect, inner: (f64, f64)) -> Rect {
    let f = normalized(frame);
    let (fw, fh) = (f[2] - f[0], f[3] - f[1]);
    let (w, h) = (inner.0.max(1e-6), inner.1.max(1e-6));
    let k = (fw / w).min(fh / h);
    let (w, h) = (w * k, h * k);
    let (x0, y0) = (f[0] + (fw - w) / 2.0, f[1] + (fh - h) / 2.0);
    [x0, y0, x0 + w, y0 + h]
}

/// The matrix `[a, b, c, d, e, f]` that moves and stretches box `from` onto box `to` (both with
/// y in the same direction).
pub fn rect_to_rect(from: Rect, to: Rect) -> [f64; 6] {
    let (fw, fh) = ((from[2] - from[0]).max(1e-6), (from[3] - from[1]).max(1e-6));
    let (sx, sy) = ((to[2] - to[0]) / fw, (to[3] - to[1]) / fh);
    [sx, 0.0, 0.0, sy, to[0] - from[0] * sx, to[1] - from[1] * sy]
}

/// How near the top or bottom edge of the view a dragged picture starts to scroll it, in pixels.
const SCROLL_ZONE: f64 = 56.0;
/// The most a dragged picture scrolls the view in one step (about a sixtieth of a second), in
/// pixels.
const SCROLL_MAX: f64 = 20.0;

/// The page under `point`, from each page's box (all in one frame of reference). Pages are
/// listed as (number, box).
pub fn page_under(pages: &[(usize, Rect)], point: (f64, f64)) -> Option<usize> {
    pages
        .iter()
        .find(|(_, r)| point.0 >= r[0] && point.0 < r[2] && point.1 >= r[1] && point.1 < r[3])
        .map(|(i, _)| *i)
}

/// `rect` kept fully inside a page of `page` points: shrunk, keeping its shape, only when it is
/// larger than the page, then moved in until it fits.
pub fn fit_on_page(rect: Rect, page: (f64, f64)) -> Rect {
    let r = normalized(rect);
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    let k = (page.0 / w.max(1e-6)).min(page.1 / h.max(1e-6)).min(1.0);
    let (w, h) = (w * k, h * k);
    let x0 = r[0].clamp(0.0, (page.0 - w).max(0.0));
    let y0 = r[1].clamp(0.0, (page.1 - h).max(0.0));
    [x0, y0, x0 + w, y0 + h]
}

/// How far to scroll the view now (pixels, negative is up) for a dragged picture whose pointer
/// is `y` pixels from the top of a view `height` pixels tall: nothing in the middle, faster
/// the nearer the edge (and past it).
pub fn autoscroll(y: f64, height: f64) -> f64 {
    let zone = SCROLL_ZONE.min(height / 3.0);
    if zone <= 0.0 {
        return 0.0;
    }
    let depth = if y < zone {
        -(zone - y)
    } else if y > height - zone {
        y - (height - zone)
    } else {
        return 0.0;
    };
    (depth / zone).clamp(-1.0, 1.0) * SCROLL_MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: (f64, f64) = (600.0, 800.0);

    fn close(a: Rect, b: Rect) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    #[test]
    fn text_starts_in_the_free_room_nearest_the_click() {
        let area = [72.0, 72.0, 528.0, 728.0];
        let room = |taken: &[Rect], y| free_room(area, taken, y, 24.0);
        assert_eq!(room(&[], 500.0), area);
        // One picture in the middle: above it, under it, and beside it.
        let one = [[100.0, 200.0, 500.0, 400.0]];
        assert_eq!(room(&one, 10.0), [72.0, 72.0, 528.0, 200.0]);
        assert_eq!(room(&one, 600.0), [72.0, 400.0, 528.0, 728.0]);
        assert_eq!(room(&one, 300.0), [72.0, 400.0, 528.0, 728.0]);
        // One above the text's first line leaves no room over it.
        let high = [[60.0, 50.0, 540.0, 360.0]];
        assert_eq!(room(&high, 60.0), [72.0, 360.0, 528.0, 728.0]);
        // Two that overlap, given in any order, and one in the margin that takes nothing.
        let more = [
            [100.0, 300.0, 300.0, 500.0],
            [200.0, 200.0, 400.0, 350.0],
            [0.0, 600.0, 60.0, 650.0],
        ];
        assert_eq!(room(&more, 340.0), [72.0, 72.0, 528.0, 200.0]);
        assert_eq!(room(&more, 360.0), [72.0, 500.0, 528.0, 728.0]);
        // No room at all: the whole area.
        assert_eq!(room(&[[0.0, 0.0, 600.0, 800.0]], 300.0), area);
    }

    #[test]
    fn a_small_picture_keeps_its_size_and_is_centred_in_what_is_visible() {
        let r = placement((100.0, 50.0), PAGE, [0.0, 400.0, 600.0, 800.0]);
        assert!(close(r, [250.0, 575.0, 350.0, 625.0]), "{r:?}");
    }

    #[test]
    fn a_wide_picture_is_shrunk_to_half_the_page_width_keeping_its_shape() {
        let r = placement((1200.0, 600.0), PAGE, [0.0, 0.0, 600.0, 800.0]);
        assert!(close(r, [150.0, 325.0, 450.0, 475.0]), "{r:?}");
        assert!(((r[2] - r[0]) / (r[3] - r[1]) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn a_very_tall_picture_is_held_to_four_fifths_of_the_page_height() {
        let r = placement((100.0, 4000.0), PAGE, [0.0, 0.0, 600.0, 800.0]);
        assert!((r[3] - r[1] - 640.0).abs() < 1e-9, "{r:?}");
        assert!(r[1] >= 0.0 && r[3] <= 800.0);
    }

    #[test]
    fn a_picture_never_leaves_the_page_even_when_the_visible_part_is_at_its_edge() {
        let r = placement((100.0, 100.0), PAGE, [0.0, 790.0, 20.0, 800.0]);
        assert!(r[0] >= 0.0 && r[3] <= 800.0 && r[2] <= 600.0, "{r:?}");
        assert!((r[2] - r[0] - 100.0).abs() < 1e-9);
    }

    #[test]
    fn the_background_rule_looks_at_the_share_of_the_page_covered() {
        assert!(is_background([0.0, 0.0, 600.0, 800.0], PAGE));
        assert!(is_background([10.0, 10.0, 590.0, 790.0], PAGE));
        assert!(!is_background([0.0, 0.0, 600.0, 400.0], PAGE));
        // Exactly 80 % is not more than 80 %.
        assert!(!is_background([0.0, 0.0, 600.0, 640.0], PAGE));
        assert!(is_background([0.0, 0.0, 600.0, 641.0], PAGE));
    }

    #[test]
    fn a_group_is_framed_by_what_it_paints() {
        // A header in a group whose own box is the page: the frame is the header.
        let header = [[430.0, 26.0, 510.0, 41.0], [316.0, 27.0, 425.0, 41.0]];
        assert_eq!(group_frame(&header, PAGE), Some([316.0, 26.0, 510.0, 41.0]));
        // Nothing to see, nothing to pick.
        assert_eq!(group_frame(&[], PAGE), None);
        // The header and the page number as one group: the frame would be the page.
        let far = [[40.0, 20.0, 560.0, 40.0], [290.0, 770.0, 310.0, 780.0]];
        assert_eq!(group_frame(&far, PAGE), None);
        // A picture over the whole page with a title on it is one thing.
        let cover = [[0.0, 0.0, 600.0, 800.0], [40.0, 20.0, 560.0, 40.0]];
        assert_eq!(group_frame(&cover, PAGE), Some([0.0, 0.0, 600.0, 800.0]));
        // A hairline gets a height.
        assert_eq!(
            group_frame(&[[50.0, 100.0, 150.0, 100.0]], PAGE),
            Some([50.0, 99.5, 150.0, 100.5])
        );
    }

    #[test]
    fn the_topmost_picture_under_a_point_is_hit() {
        let list = [
            ('a', [0.0, 0.0, 100.0, 100.0]),
            ('b', [50.0, 50.0, 150.0, 150.0]),
        ];
        assert_eq!(pick(&list, (75.0, 75.0)).map(|p| p.0), Some('b'));
        assert_eq!(pick(&list, (10.0, 10.0)).map(|p| p.0), Some('a'));
        assert_eq!(pick(&list, (140.0, 140.0)).map(|p| p.0), Some('b'));
        assert_eq!(pick(&list, (300.0, 10.0)), None);
        // A point just outside still counts (a point of slack), two points do not.
        assert_eq!(pick(&list, (100.5, 10.0)).map(|p| p.0), Some('a'));
        assert_eq!(pick(&list, (102.0, 10.0)), None);
    }

    #[test]
    fn a_handle_is_found_at_each_corner() {
        let r = [100.0, 100.0, 200.0, 180.0];
        assert_eq!(handle_at(r, (101.0, 99.0), 4.0), Some(Corner::TopLeft));
        assert_eq!(handle_at(r, (199.0, 101.0), 4.0), Some(Corner::TopRight));
        assert_eq!(handle_at(r, (101.0, 182.0), 4.0), Some(Corner::BottomLeft));
        assert_eq!(handle_at(r, (203.0, 183.0), 4.0), Some(Corner::BottomRight));
        assert_eq!(handle_at(r, (150.0, 140.0), 4.0), None);
    }

    #[test]
    fn dragging_a_corner_keeps_the_opposite_corner_and_the_shape() {
        let r = [100.0, 100.0, 200.0, 150.0];
        // Bottom right dragged out along the diagonal.
        let n = resize(r, Corner::BottomRight, (300.0, 200.0));
        assert!(close(n, [100.0, 100.0, 300.0, 200.0]), "{n:?}");
        // Top left dragged in: the bottom right stays.
        let n = resize(r, Corner::TopLeft, (150.0, 125.0));
        assert!(close(n, [150.0, 125.0, 200.0, 150.0]), "{n:?}");
        // Off the diagonal: the farther side decides, the shape stays 2:1.
        let n = resize(r, Corner::BottomRight, (400.0, 120.0));
        assert!(close(n, [100.0, 100.0, 400.0, 250.0]), "{n:?}");
        let n = resize(r, Corner::TopRight, (180.0, -100.0));
        assert!(((n[2] - n[0]) / (n[3] - n[1]) - 2.0).abs() < 1e-9);
        assert!(
            (n[0] - 100.0).abs() < 1e-9 && (n[3] - 150.0).abs() < 1e-9,
            "{n:?}"
        );
    }

    #[test]
    fn dragging_a_corner_past_the_opposite_one_stops_at_the_least_size() {
        let r = [100.0, 100.0, 200.0, 150.0];
        let n = resize(r, Corner::BottomRight, (50.0, 20.0));
        assert!(
            (n[2] - n[0] - MIN_SIZE.max(MIN_SIZE * 2.0)).abs() < 1e-9,
            "{n:?}"
        );
        assert!(((n[2] - n[0]) / (n[3] - n[1]) - 2.0).abs() < 1e-9);
        assert!((n[0] - 100.0).abs() < 1e-9 && (n[1] - 100.0).abs() < 1e-9);
    }

    #[test]
    fn moving_shifts_both_corners() {
        assert!(close(
            translate([1.0, 2.0, 3.0, 4.0], 10.0, -2.0),
            [11.0, 0.0, 13.0, 2.0]
        ));
    }

    #[test]
    fn the_matrix_between_two_boxes_maps_the_corners() {
        let from = [10.0, 20.0, 110.0, 70.0];
        let to = [0.0, 0.0, 200.0, 100.0];
        let [a, _, _, d, e, f] = rect_to_rect(from, to);
        assert!((a * from[0] + e - to[0]).abs() < 1e-9);
        assert!((a * from[2] + e - to[2]).abs() < 1e-9);
        assert!((d * from[1] + f - to[1]).abs() < 1e-9);
        assert!((d * from[3] + f - to[3]).abs() < 1e-9);
        // A plain move is a matrix of ones and an offset.
        let m = rect_to_rect(from, translate(from, 5.0, -3.0));
        assert!(
            (m[0] - 1.0).abs() < 1e-9 && (m[3] - 1.0).abs() < 1e-9 && m[4] == 5.0 && m[5] == -3.0
        );
    }
}

#[cfg(test)]
mod drag_tests {
    use super::*;

    #[test]
    fn page_under_finds_the_page_holding_the_point() {
        let pages = [
            (2, [0.0, 0.0, 100.0, 140.0]),
            (3, [0.0, 150.0, 100.0, 290.0]),
        ];
        assert_eq!(page_under(&pages, (50.0, 10.0)), Some(2));
        assert_eq!(page_under(&pages, (50.0, 200.0)), Some(3));
        assert_eq!(page_under(&pages, (50.0, 145.0)), None);
        assert_eq!(page_under(&pages, (150.0, 10.0)), None);
    }

    #[test]
    fn fit_keeps_a_picture_inside_the_page() {
        assert_eq!(
            fit_on_page([-5.0, 90.0, 35.0, 130.0], (100.0, 120.0)),
            [0.0, 80.0, 40.0, 120.0]
        );
        assert_eq!(
            fit_on_page([10.0, 10.0, 30.0, 20.0], (100.0, 120.0)),
            [10.0, 10.0, 30.0, 20.0]
        );
    }

    #[test]
    fn fit_shrinks_a_picture_larger_than_the_page_keeping_its_shape() {
        let r = fit_on_page([20.0, 20.0, 220.0, 120.0], (100.0, 120.0));
        assert!((r[2] - r[0] - 100.0).abs() < 1e-9 && (r[3] - r[1] - 50.0).abs() < 1e-9);
        assert_eq!((r[0], r[2]), (0.0, 100.0));
        assert!(r[1] >= 0.0 && r[3] <= 120.0);
    }

    #[test]
    fn autoscroll_is_still_in_the_middle_and_faster_at_the_edges() {
        assert_eq!(autoscroll(300.0, 600.0), 0.0);
        assert!(autoscroll(40.0, 600.0) < 0.0);
        assert!(autoscroll(10.0, 600.0) < autoscroll(40.0, 600.0));
        assert!(autoscroll(580.0, 600.0) > 0.0);
        assert_eq!(autoscroll(-500.0, 600.0), -SCROLL_MAX);
        assert_eq!(autoscroll(900.0, 600.0), SCROLL_MAX);
        assert_eq!(autoscroll(5.0, 0.0), 0.0);
    }
}
