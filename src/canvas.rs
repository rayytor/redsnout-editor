//! Interactive object canvas math: 8-handle & rotation geometry, free vs aspect-locked resize,
//! affine shear/transform matrices, smart guide snapping, multi-object alignment/distribution/
//! size-matching, rulers & guides, grid snapping, and page range parsing.
//!
//! Pure geometry and state logic — no GTK or PDF engine coupling, fully unit-tested.

use crate::pictures::{self, MIN_SIZE, Rect};

/// Default distance in points within which moving/resizing objects snap to guides & other objects.
pub const SNAP_THRESHOLD_PT: f64 = 6.0;

/// Screen-pixel offset of the rotation handle above the top-center edge of a selection box.
pub const ROTATE_HANDLE_OFFSET_PX: f64 = 18.0;

/// Filter restricting which object types can be picked in Object Selection mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ObjectFilter {
    #[default]
    All,
    Text,
    Images,
    Shapes,
}

impl ObjectFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Text, Self::Images, Self::Shapes];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All Objects",
            Self::Text => "Text Only",
            Self::Images => "Images Only",
            Self::Shapes => "Shapes Only",
        }
    }
}

/// All 8 resize handles plus the rotation handle above top-center.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Rotate,
}

impl Handle {
    pub const RESIZE: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    pub fn cursor(self) -> &'static str {
        match self {
            Self::TopLeft | Self::BottomRight => "nwse-resize",
            Self::TopRight | Self::BottomLeft => "nesw-resize",
            Self::Top | Self::Bottom => "ns-resize",
            Self::Left | Self::Right => "ew-resize",
            Self::Rotate => "grab",
        }
    }
}

/// Position of `handle` in view points (y down) for `rect`, given `per_point` pixels per point.
pub fn handle_point(rect: Rect, handle: Handle, per_point: f64) -> (f64, f64) {
    let r = pictures::normalized(rect);
    let cx = (r[0] + r[2]) * 0.5;
    let cy = (r[1] + r[3]) * 0.5;
    let rot_off = ROTATE_HANDLE_OFFSET_PX / per_point.max(0.05);
    match handle {
        Handle::TopLeft => (r[0], r[1]),
        Handle::Top => (cx, r[1]),
        Handle::TopRight => (r[2], r[1]),
        Handle::Right => (r[2], cy),
        Handle::BottomRight => (r[2], r[3]),
        Handle::Bottom => (cx, r[3]),
        Handle::BottomLeft => (r[0], r[3]),
        Handle::Left => (r[0], cy),
        Handle::Rotate => (cx, r[1] - rot_off),
    }
}

/// Finds which handle (if any) of `rect` is hit by `point` (view points), with hit radius
/// `radius_px` screen pixels.
pub fn handle_at(
    rect: Rect,
    point: (f64, f64),
    per_point: f64,
    radius_px: f64,
    include_rotate: bool,
) -> Option<Handle> {
    let radius_pt = radius_px / per_point.max(0.05);
    if include_rotate {
        let (rx, ry) = handle_point(rect, Handle::Rotate, per_point);
        if (point.0 - rx).hypot(point.1 - ry) <= radius_pt * 1.25 {
            return Some(Handle::Rotate);
        }
    }
    for h in Handle::RESIZE {
        let (hx, hy) = handle_point(rect, h, per_point);
        if (point.0 - hx).abs() <= radius_pt && (point.1 - hy).abs() <= radius_pt {
            return Some(h);
        }
    }
    None
}

/// Resizes `rect` by dragging `handle` to `pointer` (view points).
///
/// By default (`lock_aspect == false`), all 8 handles perform free resize.
/// When `lock_aspect == true` (Shift held), corner handles lock the original aspect ratio
/// strictly, and edge handles scale the perpendicular dimension proportionally about the center.
pub fn resize_rect(
    rect: Rect,
    handle: Handle,
    pointer: (f64, f64),
    lock_aspect: bool,
    min_size: f64,
) -> Rect {
    let r = pictures::normalized(rect);
    let min_s = min_size.max(1.0);
    let w0 = (r[2] - r[0]).max(1e-6);
    let h0 = (r[3] - r[1]).max(1e-6);
    let aspect = w0 / h0;

    if !lock_aspect {
        let [mut x0, mut y0, mut x1, mut y1] = r;
        match handle {
            Handle::TopLeft => {
                x0 = pointer.0.min(x1 - min_s);
                y0 = pointer.1.min(y1 - min_s);
            }
            Handle::Top => {
                y0 = pointer.1.min(y1 - min_s);
            }
            Handle::TopRight => {
                x1 = pointer.0.max(x0 + min_s);
                y0 = pointer.1.min(y1 - min_s);
            }
            Handle::Right => {
                x1 = pointer.0.max(x0 + min_s);
            }
            Handle::BottomRight => {
                x1 = pointer.0.max(x0 + min_s);
                y1 = pointer.1.max(y0 + min_s);
            }
            Handle::Bottom => {
                y1 = pointer.1.max(y0 + min_s);
            }
            Handle::BottomLeft => {
                x0 = pointer.0.min(x1 - min_s);
                y1 = pointer.1.max(y0 + min_s);
            }
            Handle::Left => {
                x0 = pointer.0.min(x1 - min_s);
            }
            Handle::Rotate => return r,
        }
        return [x0, y0, x1, y1];
    }

    // Aspect-locked resize (Shift held).
    match handle {
        Handle::TopLeft | Handle::TopRight | Handle::BottomLeft | Handle::BottomRight => {
            let (fx, fy, sx, sy) = match handle {
                Handle::TopLeft => (r[2], r[3], -1.0, -1.0),
                Handle::TopRight => (r[0], r[3], 1.0, -1.0),
                Handle::BottomLeft => (r[2], r[1], -1.0, 1.0),
                Handle::BottomRight => (r[0], r[1], 1.0, 1.0),
                _ => unreachable!(),
            };
            let dx = (pointer.0 - fx) * sx;
            let dy = (pointer.1 - fy) * sy;
            let min_w = min_s.max(min_s * aspect);
            let w = dx.max(dy * aspect).max(min_w);
            let h = w / aspect;
            pictures::normalized([fx, fy, fx + sx * w, fy + sy * h])
        }
        Handle::Left | Handle::Right => {
            let (fx, sx) = if handle == Handle::Left {
                (r[2], -1.0)
            } else {
                (r[0], 1.0)
            };
            let min_w = min_s.max(min_s * aspect);
            let w = ((pointer.0 - fx) * sx).max(min_w);
            let h = w / aspect;
            let cy = (r[1] + r[3]) * 0.5;
            pictures::normalized([fx, cy - h * 0.5, fx + sx * w, cy + h * 0.5])
        }
        Handle::Top | Handle::Bottom => {
            let (fy, sy) = if handle == Handle::Top {
                (r[3], -1.0)
            } else {
                (r[1], 1.0)
            };
            let min_h = min_s.max(min_s / aspect);
            let h = ((pointer.1 - fy) * sy).max(min_h);
            let w = h * aspect;
            let cx = (r[0] + r[2]) * 0.5;
            pictures::normalized([cx - w * 0.5, fy, cx + w * 0.5, fy + sy * h])
        }
        Handle::Rotate => r,
    }
}

/// Computes the clockwise rotation angle in degrees from dragging the rotation handle of `rect`
/// to `pointer` (view space, y down). `0°` is directly above the center; positive is clockwise.
/// When `snap_15` is true (Shift held), snaps to the nearest 15° increment.
pub fn rotation_angle_deg(rect: Rect, pointer: (f64, f64), snap_15: bool) -> f64 {
    let r = pictures::normalized(rect);
    let cx = (r[0] + r[2]) * 0.5;
    let cy = (r[1] + r[3]) * 0.5;
    let dx = pointer.0 - cx;
    let dy = pointer.1 - cy;
    // Straight up is (0, -1), which should map to 0°. Clockwise toward (+1, 0) is +90°.
    let raw = dx.atan2(-dy).to_degrees();
    let deg = if snap_15 {
        (raw / 15.0).round() * 15.0
    } else {
        raw
    };
    normalize_angle(deg)
}

/// Normalizes an angle in degrees to `(-180.0, 180.0]`.
pub fn normalize_angle(mut deg: f64) -> f64 {
    deg %= 360.0;
    if deg > 180.0 {
        deg -= 360.0;
    } else if deg <= -180.0 {
        deg += 360.0;
    }
    if deg.abs() < 1e-9 { 0.0 } else { deg }
}

/// Builds a PDF user-space affine matrix `[a, b, c, d, e, f]` applying horizontal shear
/// `shear_x_deg` and vertical shear `shear_y_deg` around the center of `user_rect`.
///
/// The matrix maps `(x, y)` to:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
pub fn shear_affine_matrix(user_rect: Rect, shear_x_deg: f64, shear_y_deg: f64) -> [f64; 6] {
    let r = pictures::normalized(user_rect);
    let cx = (r[0] + r[2]) * 0.5;
    let cy = (r[1] + r[3]) * 0.5;
    let sx = shear_x_deg.clamp(-80.0, 80.0).to_radians().tan();
    let sy = shear_y_deg.clamp(-80.0, 80.0).to_radians().tan();
    // Translate(-cx, -cy) -> Shear(sx, sy) -> Translate(+cx, +cy)
    // Shear matrix: [1, sy, sx, 1, 0, 0]
    // x' = (x - cx) + sx*(y - cy) + cx = x + sx*y - sx*cy
    // y' = sy*(x - cx) + (y - cy) + cy = sy*x + y - sy*cx
    [1.0, sy, sx, 1.0, -sx * cy, -sy * cx]
}

/// A live alignment guide line drawn across a page in view points (y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideLine {
    /// `true` for a horizontal guide line (`y = pos_pt`), `false` for vertical (`x = pos_pt`).
    pub horizontal: bool,
    pub pos_pt: f64,
    /// Start and end along the perpendicular axis in points.
    pub span: (f64, f64),
    /// `true` when snapped to a user-placed ruler guide (drawn cyan), `false` for smart guide (green).
    pub is_user_guide: bool,
}

/// User-placed ruler guides on a single page (in view points).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageGuides {
    pub horizontal: Vec<f64>,
    pub vertical: Vec<f64>,
}

/// Grid overlay and snapping configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridConfig {
    pub visible: bool,
    pub snap: bool,
    /// Major grid spacing in PDF points (e.g. 28.3465 pt = 10 mm, 36 pt = 0.5 in).
    pub spacing_pt: f64,
    /// Number of subdivisions per major cell (e.g. 4).
    pub subdivisions: u32,
    /// Major grid line color (RGB 0–1).
    pub color_rgb: [f64; 3],
}

impl Default for GridConfig {
    fn default() -> Self {
        Self {
            visible: false,
            snap: false,
            spacing_pt: 36.0, // 0.5 in
            subdivisions: 4,
            color_rgb: [0.35, 0.55, 0.85],
        }
    }
}

impl GridConfig {
    /// Effective snap step in points (subdivision spacing when subdivisions > 1).
    pub fn snap_step_pt(&self) -> f64 {
        let div = self.subdivisions.max(1) as f64;
        (self.spacing_pt / div).max(1.0)
    }
}

/// What a moved or resized box can be lined up with.
#[derive(Clone, Copy, Debug)]
pub struct Surroundings<'a> {
    /// The boxes of the other objects on the page.
    pub others: &'a [Rect],
    pub page_size: (f64, f64),
    pub margin_pt: f64,
    pub guides: &'a PageGuides,
    pub grid: Option<&'a GridConfig>,
    /// How near (points) a box must come to be pulled onto a line.
    pub threshold_pt: f64,
}

/// Snaps a moving box `moving` against other objects on the page, page margins, page center,
/// user ruler guides, and (when enabled) the grid. Returns `(snapped_rect, active_guide_lines)`.
pub fn snap_move(moving: Rect, near: &Surroundings) -> (Rect, Vec<GuideLine>) {
    let Surroundings {
        others,
        page_size,
        margin_pt,
        guides: user_guides,
        grid,
        threshold_pt,
    } = *near;
    let r = pictures::normalized(moving);
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    let cx = (r[0] + r[2]) * 0.5;
    let cy = (r[1] + r[3]) * 0.5;

    let mut x_targets: Vec<(f64, (f64, f64), bool)> = Vec::new();
    let mut y_targets: Vec<(f64, (f64, f64), bool)> = Vec::new();

    let (pw, ph) = page_size;
    // User ruler guides, first: one that lies on the page's middle or margin wins over it.
    for &gx in &user_guides.vertical {
        x_targets.push((gx, (0.0, ph), true));
    }
    for &gy in &user_guides.horizontal {
        y_targets.push((gy, (0.0, pw), true));
    }

    // Page center and margins.
    x_targets.push((pw * 0.5, (0.0, ph), false));
    y_targets.push((ph * 0.5, (0.0, pw), false));
    if margin_pt > 0.0 && margin_pt * 2.0 < pw {
        x_targets.push((margin_pt, (0.0, ph), false));
        x_targets.push((pw - margin_pt, (0.0, ph), false));
    }
    if margin_pt > 0.0 && margin_pt * 2.0 < ph {
        y_targets.push((margin_pt, (0.0, pw), false));
        y_targets.push((ph - margin_pt, (0.0, pw), false));
    }

    // Other objects' left/center/right and top/center/bottom.
    for &o in others {
        let o = pictures::normalized(o);
        let ocx = (o[0] + o[2]) * 0.5;
        let ocy = (o[1] + o[3]) * 0.5;
        let y_span = (o[1].min(r[1]), o[3].max(r[3]));
        let x_span = (o[0].min(r[0]), o[2].max(r[2]));
        x_targets.push((o[0], y_span, false));
        x_targets.push((ocx, y_span, false));
        x_targets.push((o[2], y_span, false));
        y_targets.push((o[1], x_span, false));
        y_targets.push((ocy, x_span, false));
        y_targets.push((o[3], x_span, false));
    }

    // A grid that is snapped to has the say, but for the guides placed by hand.
    if grid.is_some_and(|g| g.snap) {
        x_targets.retain(|&(_, _, is_user)| is_user);
        y_targets.retain(|&(_, _, is_user)| is_user);
    }

    let mut best_dx: Option<(f64, f64, GuideLine)> = None;
    for candidate_x in [r[0], cx, r[2]] {
        for &(tx, span, is_user) in &x_targets {
            let delta = tx - candidate_x;
            let dist = delta.abs();
            if dist <= threshold_pt && best_dx.is_none_or(|(b, _, _)| dist < b) {
                best_dx = Some((
                    dist,
                    delta,
                    GuideLine {
                        horizontal: false,
                        pos_pt: tx,
                        span,
                        is_user_guide: is_user,
                    },
                ));
            }
        }
    }

    let mut best_dy: Option<(f64, f64, GuideLine)> = None;
    for candidate_y in [r[1], cy, r[3]] {
        for &(ty, span, is_user) in &y_targets {
            let delta = ty - candidate_y;
            let dist = delta.abs();
            if dist <= threshold_pt && best_dy.is_none_or(|(b, _, _)| dist < b) {
                best_dy = Some((
                    dist,
                    delta,
                    GuideLine {
                        horizontal: true,
                        pos_pt: ty,
                        span,
                        is_user_guide: is_user,
                    },
                ));
            }
        }
    }

    let mut dx = best_dx.map_or(0.0, |(_, d, _)| d);
    let mut dy = best_dy.map_or(0.0, |(_, d, _)| d);
    let mut lines = Vec::new();
    if let Some((_, _, g)) = best_dx {
        lines.push(g);
    } else if let Some(grid) = grid.filter(|g| g.snap) {
        let step = grid.snap_step_pt();
        let snapped_x = (r[0] / step).round() * step;
        dx = snapped_x - r[0];
    }
    if let Some((_, _, g)) = best_dy {
        lines.push(g);
    } else if let Some(grid) = grid.filter(|g| g.snap) {
        let step = grid.snap_step_pt();
        let snapped_y = (r[1] / step).round() * step;
        dy = snapped_y - r[1];
    }

    let snapped = [r[0] + dx, r[1] + dy, r[0] + dx + w, r[1] + dy + h];
    (snapped, lines)
}

/// Snaps the active moving edges of a resized box `resized` (given `handle`) to smart guides
/// and/or grid. Returns `(snapped_rect, active_guide_lines)`.
pub fn snap_resize(resized: Rect, handle: Handle, near: &Surroundings) -> (Rect, Vec<GuideLine>) {
    let Surroundings {
        others,
        page_size,
        margin_pt,
        guides: user_guides,
        grid,
        threshold_pt,
    } = *near;
    let mut r = pictures::normalized(resized);
    let (pw, ph) = page_size;
    let mut x_targets: Vec<(f64, (f64, f64), bool)> = vec![(pw * 0.5, (0.0, ph), false)];
    let mut y_targets: Vec<(f64, (f64, f64), bool)> = vec![(ph * 0.5, (0.0, pw), false)];
    if margin_pt > 0.0 && margin_pt * 2.0 < pw {
        x_targets.push((margin_pt, (0.0, ph), false));
        x_targets.push((pw - margin_pt, (0.0, ph), false));
    }
    if margin_pt > 0.0 && margin_pt * 2.0 < ph {
        y_targets.push((margin_pt, (0.0, pw), false));
        y_targets.push((ph - margin_pt, (0.0, pw), false));
    }
    for &gx in &user_guides.vertical {
        x_targets.push((gx, (0.0, ph), true));
    }
    for &gy in &user_guides.horizontal {
        y_targets.push((gy, (0.0, pw), true));
    }
    for &o in others {
        let o = pictures::normalized(o);
        let y_span = (o[1].min(r[1]), o[3].max(r[3]));
        let x_span = (o[0].min(r[0]), o[2].max(r[2]));
        x_targets.push((o[0], y_span, false));
        x_targets.push((o[2], y_span, false));
        y_targets.push((o[1], x_span, false));
        y_targets.push((o[3], x_span, false));
    }

    // A grid that is snapped to has the say, but for the guides placed by hand.
    if grid.is_some_and(|g| g.snap) {
        x_targets.retain(|&(_, _, is_user)| is_user);
        y_targets.retain(|&(_, _, is_user)| is_user);
    }

    let snap_x_idx = match handle {
        Handle::TopLeft | Handle::Left | Handle::BottomLeft => Some(0usize),
        Handle::TopRight | Handle::Right | Handle::BottomRight => Some(2usize),
        _ => None,
    };
    let snap_y_idx = match handle {
        Handle::TopLeft | Handle::Top | Handle::TopRight => Some(1usize),
        Handle::BottomLeft | Handle::Bottom | Handle::BottomRight => Some(3usize),
        _ => None,
    };

    let mut lines = Vec::new();
    if let Some(idx) = snap_x_idx {
        let mut best: Option<(f64, f64, GuideLine)> = None;
        for &(tx, span, is_user) in &x_targets {
            let dist = (tx - r[idx]).abs();
            if dist <= threshold_pt && best.is_none_or(|(b, _, _)| dist < b) {
                best = Some((
                    dist,
                    tx,
                    GuideLine {
                        horizontal: false,
                        pos_pt: tx,
                        span,
                        is_user_guide: is_user,
                    },
                ));
            }
        }
        if let Some((_, tx, g)) = best {
            let valid = if idx == 0 {
                r[2] - tx >= MIN_SIZE
            } else {
                tx - r[0] >= MIN_SIZE
            };
            if valid {
                r[idx] = tx;
                lines.push(g);
            }
        } else if let Some(grid) = grid.filter(|g| g.snap) {
            let step = grid.snap_step_pt();
            let snapped = (r[idx] / step).round() * step;
            let valid = if idx == 0 {
                r[2] - snapped >= MIN_SIZE
            } else {
                snapped - r[0] >= MIN_SIZE
            };
            if valid {
                r[idx] = snapped;
            }
        }
    }

    if let Some(idx) = snap_y_idx {
        let mut best: Option<(f64, f64, GuideLine)> = None;
        for &(ty, span, is_user) in &y_targets {
            let dist = (ty - r[idx]).abs();
            if dist <= threshold_pt && best.is_none_or(|(b, _, _)| dist < b) {
                best = Some((
                    dist,
                    ty,
                    GuideLine {
                        horizontal: true,
                        pos_pt: ty,
                        span,
                        is_user_guide: is_user,
                    },
                ));
            }
        }
        if let Some((_, ty, g)) = best {
            let valid = if idx == 1 {
                r[3] - ty >= MIN_SIZE
            } else {
                ty - r[1] >= MIN_SIZE
            };
            if valid {
                r[idx] = ty;
                lines.push(g);
            }
        } else if let Some(grid) = grid.filter(|g| g.snap) {
            let step = grid.snap_step_pt();
            let snapped = (r[idx] / step).round() * step;
            let valid = if idx == 1 {
                r[3] - snapped >= MIN_SIZE
            } else {
                snapped - r[1] >= MIN_SIZE
            };
            if valid {
                r[idx] = snapped;
            }
        }
    }

    (r, lines)
}

/// Alignment modes for selected objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignKind {
    Left,
    CenterH,
    Right,
    Top,
    CenterV,
    Bottom,
}

/// Center-on-page modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenterPageKind {
    Horizontal,
    Vertical,
    Both,
}

/// Even distribution modes (for 3+ objects).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DistributeKind {
    Horizontal,
    Vertical,
}

/// Match-size modes relative to the anchor object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchSizeKind {
    Width,
    Height,
    Both,
}

/// Computes `(dx, dy)` view-space translation deltas for each rect in `rects`.
/// When 1 object is selected, aligns against the page bounds `[0, 0, pw, ph]`.
/// When 2+ objects are selected, aligns every other object to `rects[anchor]`.
pub fn compute_align(
    rects: &[Rect],
    anchor: usize,
    page_size: (f64, f64),
    kind: AlignKind,
) -> Vec<[f64; 2]> {
    if rects.is_empty() {
        return Vec::new();
    }
    let reference = if rects.len() == 1 {
        [0.0, 0.0, page_size.0, page_size.1]
    } else {
        pictures::normalized(rects[anchor.min(rects.len() - 1)])
    };
    let ref_cx = (reference[0] + reference[2]) * 0.5;
    let ref_cy = (reference[1] + reference[3]) * 0.5;

    rects
        .iter()
        .map(|&raw| {
            let r = pictures::normalized(raw);
            let cx = (r[0] + r[2]) * 0.5;
            let cy = (r[1] + r[3]) * 0.5;
            match kind {
                AlignKind::Left => [reference[0] - r[0], 0.0],
                AlignKind::CenterH => [ref_cx - cx, 0.0],
                AlignKind::Right => [reference[2] - r[2], 0.0],
                AlignKind::Top => [0.0, reference[1] - r[1]],
                AlignKind::CenterV => [0.0, ref_cy - cy],
                AlignKind::Bottom => [0.0, reference[3] - r[3]],
            }
        })
        .collect()
}

/// Computes `(dx, dy)` view-space deltas to center the selection bounding box on the page.
pub fn compute_center_on_page(
    rects: &[Rect],
    page_size: (f64, f64),
    kind: CenterPageKind,
) -> Vec<[f64; 2]> {
    if rects.is_empty() {
        return Vec::new();
    }
    let mut union = pictures::normalized(rects[0]);
    for &r in &rects[1..] {
        let r = pictures::normalized(r);
        union = [
            union[0].min(r[0]),
            union[1].min(r[1]),
            union[2].max(r[2]),
            union[3].max(r[3]),
        ];
    }
    let cx = (union[0] + union[2]) * 0.5;
    let cy = (union[1] + union[3]) * 0.5;
    let dx = match kind {
        CenterPageKind::Horizontal | CenterPageKind::Both => page_size.0 * 0.5 - cx,
        CenterPageKind::Vertical => 0.0,
    };
    let dy = match kind {
        CenterPageKind::Vertical | CenterPageKind::Both => page_size.1 * 0.5 - cy,
        CenterPageKind::Horizontal => 0.0,
    };
    vec![[dx, dy]; rects.len()]
}

/// Computes `(dx, dy)` view-space deltas to distribute 3+ objects with equal gaps between
/// the outermost objects. Returns zero deltas when fewer than 3 objects are provided.
pub fn compute_distribute(rects: &[Rect], kind: DistributeKind) -> Vec<[f64; 2]> {
    let n = rects.len();
    let mut deltas = vec![[0.0, 0.0]; n];
    if n < 3 {
        return deltas;
    }
    let norm: Vec<Rect> = rects.iter().map(|&r| pictures::normalized(r)).collect();
    let mut order: Vec<usize> = (0..n).collect();
    match kind {
        DistributeKind::Horizontal => {
            order.sort_by(|&a, &b| norm[a][0].total_cmp(&norm[b][0]));
            let first = norm[order[0]];
            let last = norm[order[n - 1]];
            let total_span = last[2] - first[0];
            let sum_widths: f64 = order.iter().map(|&i| norm[i][2] - norm[i][0]).sum();
            let gap = (total_span - sum_widths) / (n - 1) as f64;
            let mut cursor = first[2] + gap;
            for &idx in &order[1..n - 1] {
                let w = norm[idx][2] - norm[idx][0];
                deltas[idx][0] = cursor - norm[idx][0];
                cursor += w + gap;
            }
        }
        DistributeKind::Vertical => {
            order.sort_by(|&a, &b| norm[a][1].total_cmp(&norm[b][1]));
            let first = norm[order[0]];
            let last = norm[order[n - 1]];
            let total_span = last[3] - first[1];
            let sum_heights: f64 = order.iter().map(|&i| norm[i][3] - norm[i][1]).sum();
            let gap = (total_span - sum_heights) / (n - 1) as f64;
            let mut cursor = first[3] + gap;
            for &idx in &order[1..n - 1] {
                let h = norm[idx][3] - norm[idx][1];
                deltas[idx][1] = cursor - norm[idx][1];
                cursor += h + gap;
            }
        }
    }
    deltas
}

/// Computes target rectangles matching width, height, or both to `rects[anchor]`, keeping each
/// object's top-left corner fixed.
pub fn compute_match_size(rects: &[Rect], anchor: usize, kind: MatchSizeKind) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let target = pictures::normalized(rects[anchor.min(rects.len() - 1)]);
    let tw = (target[2] - target[0]).max(MIN_SIZE);
    let th = (target[3] - target[1]).max(MIN_SIZE);
    rects
        .iter()
        .map(|&raw| {
            let r = pictures::normalized(raw);
            let w = match kind {
                MatchSizeKind::Width | MatchSizeKind::Both => tw,
                MatchSizeKind::Height => r[2] - r[0],
            };
            let h = match kind {
                MatchSizeKind::Height | MatchSizeKind::Both => th,
                MatchSizeKind::Width => r[3] - r[1],
            };
            [r[0], r[1], r[0] + w, r[1] + h]
        })
        .collect()
}

/// Measurement units for rulers and numeric coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RulerUnit {
    #[default]
    Millimeters,
    Centimeters,
    Inches,
    Points,
}

impl RulerUnit {
    pub const ALL: [Self; 4] = [
        Self::Millimeters,
        Self::Centimeters,
        Self::Inches,
        Self::Points,
    ];

    pub fn points_per_unit(self) -> f64 {
        match self {
            Self::Millimeters => 72.0 / 25.4,
            Self::Centimeters => 72.0 / 2.54,
            Self::Inches => 72.0,
            Self::Points => 1.0,
        }
    }

    pub fn of_points(self, pt: f64) -> f64 {
        pt / self.points_per_unit()
    }

    pub fn to_points(self, value: f64) -> f64 {
        value * self.points_per_unit()
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Millimeters => "mm",
            Self::Centimeters => "cm",
            Self::Inches => "in",
            Self::Points => "pt",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Millimeters => "Millimetres (mm)",
            Self::Centimeters => "Centimetres (cm)",
            Self::Inches => "Inches (in)",
            Self::Points => "Points (pt)",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "cm" => Self::Centimeters,
            "in" => Self::Inches,
            "pt" => Self::Points,
            _ => Self::Millimeters,
        }
    }

    /// Major tick step in units and number of minor subdivisions for a given pixels-per-point zoom.
    pub fn tick_layout(self, per_point: f64) -> (f64, u32) {
        let px_per_unit = self.points_per_unit() * per_point.max(0.05);
        let candidates: &[(f64, u32)] = match self {
            Self::Millimeters => &[(5.0, 5), (10.0, 10), (20.0, 4), (50.0, 5), (100.0, 5)],
            Self::Centimeters => &[(1.0, 10), (2.0, 4), (5.0, 5), (10.0, 5)],
            Self::Inches => &[(0.5, 4), (1.0, 8), (2.0, 4), (4.0, 4)],
            Self::Points => &[(18.0, 3), (36.0, 4), (72.0, 4), (144.0, 4), (288.0, 4)],
        };
        for &(step, subs) in candidates {
            if step * px_per_unit >= 34.0 {
                return (step, subs);
            }
        }
        *candidates.last().expect("non-empty candidates")
    }
}

/// Parses a human page-range expression (`"all"`, `"even"`, `"odd"`, or `"1-5, 8, 10-12"`) into
/// sorted, deduplicated 0-based page indices within `0..total_pages`.
pub fn parse_page_range(spec: &str, total_pages: usize) -> Result<Vec<usize>, String> {
    if total_pages == 0 {
        return Err("The document has no pages.".into());
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Enter page numbers (for example: 1-5, 8) or All.".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "all" {
        return Ok((0..total_pages).collect());
    }
    if lower == "odd" {
        return Ok((0..total_pages).filter(|i| (i + 1) % 2 == 1).collect());
    }
    if lower == "even" {
        let pages: Vec<usize> = (0..total_pages).filter(|i| (i + 1) % 2 == 0).collect();
        if pages.is_empty() {
            return Err("This document has no even-numbered pages.".into());
        }
        return Ok(pages);
    }

    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            let start: usize = a
                .trim()
                .parse()
                .map_err(|_| format!("Invalid page number \"{part}\"."))?;
            let end: usize = b
                .trim()
                .parse()
                .map_err(|_| format!("Invalid page number \"{part}\"."))?;
            if start == 0 || end == 0 || start > end || end > total_pages {
                return Err(format!(
                    "Page range \"{part}\" is out of bounds (1–{total_pages})."
                ));
            }
            for p in start..=end {
                out.push(p - 1);
            }
        } else {
            let page: usize = part
                .parse()
                .map_err(|_| format!("Invalid page number \"{part}\"."))?;
            if page == 0 || page > total_pages {
                return Err(format!("Page {page} is out of bounds (1–{total_pages})."));
            }
            out.push(page - 1);
        }
    }
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        return Err("No valid pages specified.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: (f64, f64) = (600.0, 800.0);

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    fn close_rect(a: Rect, b: Rect) -> bool {
        a.iter().zip(b).all(|(x, y)| close(*x, y))
    }

    #[test]
    fn free_resize_all_8_handles_and_shift_aspect_lock() {
        let r = [100.0, 100.0, 300.0, 200.0]; // 200x100 (2:1)
        // Free corner resize changes aspect ratio freely.
        let free_br = resize_rect(r, Handle::BottomRight, (350.0, 320.0), false, MIN_SIZE);
        assert!(close_rect(free_br, [100.0, 100.0, 350.0, 320.0]));
        // Free side resize moves only that edge.
        let free_r = resize_rect(r, Handle::Right, (400.0, 500.0), false, MIN_SIZE);
        assert!(close_rect(free_r, [100.0, 100.0, 400.0, 200.0]));
        let free_t = resize_rect(r, Handle::Top, (20.0, 60.0), false, MIN_SIZE);
        assert!(close_rect(free_t, [100.0, 60.0, 300.0, 200.0]));
        let free_l = resize_rect(r, Handle::Left, (140.0, 150.0), false, MIN_SIZE);
        assert!(close_rect(free_l, [140.0, 100.0, 300.0, 200.0]));
        let free_b = resize_rect(r, Handle::Bottom, (150.0, 260.0), false, MIN_SIZE);
        assert!(close_rect(free_b, [100.0, 100.0, 300.0, 260.0]));

        // Shift-locked corner resize preserves 2:1 aspect ratio.
        let locked_br = resize_rect(r, Handle::BottomRight, (500.0, 150.0), true, MIN_SIZE);
        assert!(close_rect(locked_br, [100.0, 100.0, 500.0, 300.0]));
        assert!(close(
            (locked_br[2] - locked_br[0]) / (locked_br[3] - locked_br[1]),
            2.0
        ));

        // Shift-locked side resize scales perpendicular dimension around center.
        let locked_r = resize_rect(r, Handle::Right, (500.0, 150.0), true, MIN_SIZE);
        assert!(close_rect(locked_r, [100.0, 50.0, 500.0, 250.0]));
    }

    #[test]
    fn rotation_angle_free_and_15_degree_snap() {
        let r = [100.0, 100.0, 200.0, 200.0]; // center (150, 150)
        assert!(close(rotation_angle_deg(r, (150.0, 50.0), false), 0.0));
        assert!(close(rotation_angle_deg(r, (250.0, 150.0), false), 90.0));
        assert!(close(rotation_angle_deg(r, (50.0, 150.0), false), -90.0));
        assert!(close(rotation_angle_deg(r, (150.0, 250.0), false), 180.0));

        // 22° snaps to 15°; 23° snaps to 30°.
        let p22 = (
            150.0 + 100.0 * 22.0_f64.to_radians().sin(),
            150.0 - 100.0 * 22.0_f64.to_radians().cos(),
        );
        assert!(close(rotation_angle_deg(r, p22, true), 15.0));
        let p23 = (
            150.0 + 100.0 * 23.0_f64.to_radians().sin(),
            150.0 - 100.0 * 23.0_f64.to_radians().cos(),
        );
        assert!(close(rotation_angle_deg(r, p23, true), 30.0));
    }

    #[test]
    fn shear_affine_matrix_preserves_center_and_shears_corners() {
        let r = [100.0, 200.0, 200.0, 300.0]; // center (150, 250)
        let [a, b, c, d, e, f] = shear_affine_matrix(r, 45.0, 0.0);
        // Center stays fixed.
        assert!(close(a * 150.0 + c * 250.0 + e, 150.0));
        assert!(close(b * 150.0 + d * 250.0 + f, 250.0));
        // Top-center (150, 300) shifts right by +50 * tan(45°) = +50.
        assert!(close(a * 150.0 + c * 300.0 + e, 200.0));
        assert!(close(b * 150.0 + d * 300.0 + f, 300.0));
        // Determinant for pure horizontal shear is 1.
        assert!(close(a * d - b * c, 1.0));
    }

    #[test]
    fn smart_guides_snap_to_objects_margins_center_and_user_guides() {
        let other = [200.0, 150.0, 300.0, 250.0];
        let guides = PageGuides {
            horizontal: vec![400.0],
            vertical: vec![],
        };
        // Dragging near other's left edge (200) and user horizontal guide (400).
        let moving = [203.0, 397.0, 263.0, 447.0];
        let (snapped, lines) = snap_move(
            moving,
            &Surroundings {
                others: &[other],
                page_size: PAGE,
                margin_pt: 72.0,
                guides: &guides,
                grid: None,
                threshold_pt: SNAP_THRESHOLD_PT,
            },
        );
        assert!(close_rect(snapped, [200.0, 400.0, 260.0, 450.0]));
        assert_eq!(lines.len(), 2);
        assert!(
            lines
                .iter()
                .any(|l| !l.horizontal && close(l.pos_pt, 200.0))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.horizontal && close(l.pos_pt, 400.0) && l.is_user_guide)
        );

        // Snap to page center (300, 400) when centered nearby.
        let near_center = [252.0, 353.0, 352.0, 453.0]; // center (302, 403)
        let (snapped_c, lines_c) = snap_move(
            near_center,
            &Surroundings {
                others: &[],
                page_size: PAGE,
                margin_pt: 72.0,
                guides: &PageGuides::default(),
                grid: None,
                threshold_pt: SNAP_THRESHOLD_PT,
            },
        );
        assert!(close_rect(snapped_c, [250.0, 350.0, 350.0, 450.0]));
        assert_eq!(lines_c.len(), 2);

        // Snap to margin (72.0).
        let near_margin = [75.0, 70.0, 175.0, 170.0];
        let (snapped_m, _) = snap_move(
            near_margin,
            &Surroundings {
                others: &[],
                page_size: PAGE,
                margin_pt: 72.0,
                guides: &PageGuides::default(),
                grid: None,
                threshold_pt: SNAP_THRESHOLD_PT,
            },
        );
        assert!(close_rect(snapped_m, [72.0, 72.0, 172.0, 172.0]));
    }

    #[test]
    fn a_grid_that_is_snapped_to_wins_over_other_objects_but_not_over_a_guide() {
        let grid = GridConfig {
            snap: true,
            spacing_pt: 40.0,
            subdivisions: 4,
            ..GridConfig::default()
        };
        let others = [[112.0, 300.0, 180.0, 340.0]];
        let mut guides = PageGuides::default();
        guides.horizontal.push(216.0);
        let near = Surroundings {
            others: &others,
            page_size: PAGE,
            margin_pt: 72.0,
            guides: &guides,
            grid: Some(&grid),
            threshold_pt: SNAP_THRESHOLD_PT,
        };
        // 112 is nearer than the grid's 110, and 216 is a guide.
        let (moved, _) = snap_move([113.0, 217.0, 163.0, 267.0], &near);
        assert!(close_rect(moved, [110.0, 216.0, 160.0, 266.0]));
        let (sized, _) = snap_resize([113.0, 217.0, 163.0, 267.0], Handle::TopLeft, &near);
        assert!(close_rect(sized, [110.0, 216.0, 163.0, 267.0]));
    }

    #[test]
    fn grid_snapping_snaps_when_no_smart_guide_hit() {
        let grid = GridConfig {
            visible: true,
            snap: true,
            spacing_pt: 40.0,
            subdivisions: 4, // 10 pt snap step
            ..GridConfig::default()
        };
        let moving = [113.0, 217.0, 163.0, 267.0];
        let (snapped, lines) = snap_move(
            moving,
            &Surroundings {
                others: &[],
                page_size: PAGE,
                margin_pt: 72.0,
                guides: &PageGuides::default(),
                grid: Some(&grid),
                threshold_pt: SNAP_THRESHOLD_PT,
            },
        );
        assert!(lines.is_empty());
        assert!(close_rect(snapped, [110.0, 220.0, 160.0, 270.0]));
    }

    #[test]
    fn align_distribute_center_and_match_size_math() {
        let rects = [
            [50.0, 100.0, 150.0, 160.0],  // w=100, h=60 (anchor 0)
            [200.0, 140.0, 260.0, 240.0], // w=60, h=100
            [400.0, 200.0, 500.0, 250.0], // w=100, h=50
        ];

        // Align Left to anchor 0 (x=50).
        let left = compute_align(&rects, 0, PAGE, AlignKind::Left);
        assert!(close(left[0][0], 0.0));
        assert!(close(left[1][0], -150.0));
        assert!(close(left[2][0], -350.0));

        // Single object aligns to page right edge (600).
        let single_right = compute_align(&[rects[0]], 0, PAGE, AlignKind::Right);
        assert!(close(single_right[0][0], 450.0));

        // Distribute horizontally: span 50..500 = 450; sum widths = 260; gap = 95.
        // Object 1 should move from x=200 to 150 + 95 = 245 (dx = +45).
        let dist_h = compute_distribute(&rects, DistributeKind::Horizontal);
        assert!(close(dist_h[0][0], 0.0));
        assert!(close(dist_h[1][0], 45.0));
        assert!(close(dist_h[2][0], 0.0));

        // Center on page: union is [50, 100, 500, 250], center (275, 175) -> page center (300, 400).
        let centered = compute_center_on_page(&rects, PAGE, CenterPageKind::Both);
        assert!(close(centered[0][0], 25.0) && close(centered[0][1], 225.0));

        // Match Size to anchor 0 (100x60).
        let matched = compute_match_size(&rects, 0, MatchSizeKind::Both);
        assert!(close_rect(matched[1], [200.0, 140.0, 300.0, 200.0]));
        assert!(close_rect(matched[2], [400.0, 200.0, 500.0, 260.0]));
    }

    #[test]
    fn page_range_parser_handles_ranges_and_presets() {
        assert_eq!(parse_page_range("1-3, 5", 8).unwrap(), vec![0, 1, 2, 4]);
        assert_eq!(parse_page_range("all", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_page_range("odd", 5).unwrap(), vec![0, 2, 4]);
        assert_eq!(parse_page_range("even", 5).unwrap(), vec![1, 3]);
        assert!(parse_page_range("0-2", 5).is_err());
        assert!(parse_page_range("6", 5).is_err());
        assert!(parse_page_range("4-2", 5).is_err());
    }

    #[test]
    fn handle_hit_testing_covers_all_8_handles_and_rotate() {
        let r = [100.0, 100.0, 200.0, 180.0];
        let pp = 1.0;
        for h in Handle::RESIZE {
            let pt = handle_point(r, h, pp);
            assert_eq!(handle_at(r, pt, pp, 6.0, true), Some(h));
        }
        let rot = handle_point(r, Handle::Rotate, pp);
        assert_eq!(handle_at(r, rot, pp, 6.0, true), Some(Handle::Rotate));
        assert_eq!(handle_at(r, rot, pp, 6.0, false), None);
    }
}
