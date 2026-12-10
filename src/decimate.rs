//! What is drawn of a series, reduced to what the screen can show.
//!
//! A series can hold far more points than the plot has pixels (hundreds of
//! thousands on a plot some 2000 pixels wide). Drawing every one of them on
//! every repaint, each with its marker, is what made a large file lag on a
//! mere mouse move. Two reductions, neither of which changes what is seen:
//!
//! - `decimate_line`: of the points that fall into one pixel column, only
//!   the first, lowest, highest and last are kept, so the line covers the
//!   same pixels with at most four points per column.
//! - `sparse_markers`: where markers would lie on top of each other, only
//!   one of them is drawn. Which one is tied to the data, not to the screen
//!   (see there), so markers do not wander while panning, zooming or while
//!   rows arrive and old ones are dropped.
//!
//! Before either, `cull` drops the stretches of line that stay outside the
//! view: zoomed in, nearly all of a long series is off screen.
//!
//! Only drawing is reduced: the hover tooltip and its point snap read the
//! stored rows, so a point whose marker is not drawn is still snapped to.

/// Screen points per plot unit along x and y (both positive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    pub x: f64,
    pub y: f64,
}

impl Scale {
    /// Whether drawing reduced for `self` would look the same at `other`:
    /// within 1 %. A pan keeps the scale; a zoom or a re-fit changes it.
    pub fn close_to(self, other: Scale) -> bool {
        let close = |a: f64, b: f64| (a - b).abs() <= 0.01 * a.abs().max(b.abs());
        close(self.x, other.x) && close(self.y, other.y)
    }
}

/// A rectangle in render space: the visible part of a plot, or that plus a
/// margin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub x: (f64, f64),
    pub y: (f64, f64),
}

impl View {
    /// Not empty, and no bound infinite or NaN.
    pub fn is_valid(&self) -> bool {
        let ok = |(lo, hi): (f64, f64)| lo.is_finite() && hi.is_finite() && lo < hi;
        ok(self.x) && ok(self.y)
    }

    /// Grown on every side by `frac` of its width / height.
    pub fn expanded(&self, frac: f64) -> View {
        let grow = |(lo, hi): (f64, f64)| (lo - (hi - lo) * frac, hi + (hi - lo) * frac);
        View { x: grow(self.x), y: grow(self.y) }
    }

    pub fn contains(&self, p: &[f64; 2]) -> bool {
        self.sides(p) == 0
    }

    pub fn contains_view(&self, other: &View) -> bool {
        self.x.0 <= other.x.0 && other.x.1 <= self.x.1 && self.y.0 <= other.y.0 && other.y.1 <= self.y.1
    }

    /// The sides of the view `p` lies beyond, one bit each (0 = inside).
    /// Points sharing a bit are all on the same side of the view, and so is
    /// every line between them.
    fn sides(&self, p: &[f64; 2]) -> u8 {
        u8::from(p[0] < self.x.0)
            | u8::from(p[0] > self.x.1) << 1
            | u8::from(p[1] < self.y.0) << 2
            | u8::from(p[1] > self.y.1) << 3
    }
}

/// `run` without the points whose lines cannot be seen in `view`: a point
/// is dropped when the point kept before it, the point itself and the point
/// after it all lie beyond the same side of the view. The line then drawn
/// from the kept point to the next one stays beyond that side as well, so
/// nothing appears that was not there. Every line that enters the view
/// keeps both its ends, and a point inside keeps both its neighbours.
pub fn cull(run: &[[f64; 2]], view: &View) -> Vec<[f64; 2]> {
    let mut out: Vec<[f64; 2]> = Vec::new();
    let mut kept = 0u8; // sides of the last point kept
    for (i, p) in run.iter().enumerate() {
        let here = view.sides(p);
        let dropped = i > 0
            && i + 1 < run.len()
            && kept & here & view.sides(&run[i + 1]) != 0;
        if !dropped {
            out.push(*p);
            kept = here;
        }
    }
    out
}

/// The points to draw of one unbroken stretch of line (`run`, in render
/// space). `sorted` = x never decreases along the run: then the run is
/// reduced per pixel column (`pixels_per_point` device pixels per screen
/// point). An unsorted run (x that goes back and forth) is a path in the
/// plane, where only points landing on the pixel of the one before are
/// dropped.
pub fn decimate_line(run: &[[f64; 2]], sorted: bool, scale: Scale, pixels_per_point: f64) -> Vec<[f64; 2]> {
    if run.len() <= 4 {
        return run.to_vec();
    }
    let (sx, sy) = (scale.x * pixels_per_point, scale.y * pixels_per_point);
    let mut out: Vec<[f64; 2]> = Vec::new();
    if sorted {
        // Columns are counted from x = 0, not from the edge of the view: a
        // pan keeps every point in its column, so the reduced line does not
        // shimmer while it moves.
        let column = |p: &[f64; 2]| (p[0] * sx).floor();
        let mut start = 0;
        while start < run.len() {
            let c = column(&run[start]);
            let (mut lo, mut hi, mut end) = (start, start, start + 1);
            while end < run.len() && column(&run[end]) == c {
                if run[end][1] < run[lo][1] {
                    lo = end;
                }
                if run[end][1] > run[hi][1] {
                    hi = end;
                }
                end += 1;
            }
            // In row order, each once: start <= min(lo, hi) <= max(lo, hi) <= last
            let mut prev = None;
            for i in [start, lo.min(hi), lo.max(hi), end - 1] {
                if prev != Some(i) {
                    out.push(run[i]);
                    prev = Some(i);
                }
            }
            start = end;
        }
    } else {
        let pixel = |p: &[f64; 2]| ((p[0] * sx).floor(), (p[1] * sy).floor());
        let mut last = None;
        for (i, p) in run.iter().enumerate() {
            let cell = pixel(p);
            // The run's last point is always kept: the line ends where the
            // data does
            if last != Some(cell) || i + 1 == run.len() {
                out.push(*p);
                last = Some(cell);
            }
        }
    }
    out
}

/// Width of the marker cells along one axis: the power of two (in plot
/// units) that is at least `spacing` screen points wide, so under twice
/// that. Powers of two nest: zooming in halves a cell, and never moves a
/// boundary that stays.
fn cell_size(spacing: f64, scale: f64) -> f64 {
    2f64.powf((spacing / scale).log2().ceil())
}

/// Append to `out` the points of `run` whose marker is drawn. `min_spacing`
/// is the room one marker takes, in screen points.
///
/// - In a `sorted` run (x never decreases), a point at least `min_spacing`
///   to the right of the point before it and to the left of the point after
///   it has room, and is always marked.
/// - The plane is divided into cells some `min_spacing` wide and tall
///   (`cell_size`). Of the points sharing a cell, whose markers would
///   overlap, the first in row order is marked.
///
/// Dense data so keeps the look of a marker on every point: a marker goes
/// only where another one is already drawn on the same spot. A peak has a
/// cell to itself and stays marked.
///
/// Which markers are drawn does not depend on the view:
/// - Cells are counted from the plot's zero, and along x from the stored x
///   (`offset` is what the view adds to it): a pan, or a change of the x
///   origin, leaves every point in its cell.
/// - Zooming in splits cells: the markers drawn stay, more appear between
///   them. Zooming out is the reverse. No marker jumps to a neighbour.
/// - Rows appended later never take a cell from an earlier row. When rows
///   are dropped from the front, only the cells that lose their marked row
///   pass the marker on, to their next row.
///
/// Markers outside `view` are left out.
pub fn sparse_markers(
    run: &[[f64; 2]],
    sorted: bool,
    scale: Scale,
    min_spacing: f64,
    offset: f64,
    view: &View,
    out: &mut Vec<[f64; 2]>,
) {
    if !(min_spacing > 0.0 && min_spacing.is_finite()) {
        // Markers that take no room: nothing to thin
        out.extend(run.iter().filter(|p| view.contains(p)));
        return;
    }
    let (wx, wy) = (cell_size(min_spacing, scale.x), cell_size(min_spacing, scale.y));
    // Far from zero the cell number exceeds an i64 and saturates: such
    // points share one cell, which only draws fewer markers.
    let cell = |p: &[f64; 2]| (((p[0] - offset) / wx).floor() as i64, (p[1] / wy).floor() as i64);
    // Room is measured along x only. Measured in the plane, every point of
    // a noisy series would have "room" next to its two neighbours in time,
    // while lying on top of others.
    let apart = |a: &[f64; 2], b: &[f64; 2]| (b[0] - a[0]) * scale.x >= min_spacing;
    // Cells that have their marker. A sorted run goes through the columns
    // left to right, so only the current column's rows are remembered.
    let mut column = i64::MIN;
    let mut rows: Vec<i64> = Vec::new();
    let mut taken: std::collections::HashSet<(i64, i64)> = std::collections::HashSet::new();
    for (i, p) in run.iter().enumerate() {
        // A point outside the view still takes its cell: the cell may reach
        // into the view, and must not get a second marker there
        let (cx, cy) = cell(p);
        let first_in_cell = if sorted {
            if cx != column {
                column = cx;
                rows.clear();
            }
            let new = !rows.contains(&cy);
            if new {
                rows.push(cy);
            }
            new
        } else {
            taken.insert((cx, cy))
        };
        let has_room = sorted
            && (i == 0 || apart(&run[i - 1], p))
            && (i + 1 == run.len() || apart(p, &run[i + 1]));
        if (first_in_cell || has_room) && view.contains(p) {
            out.push(*p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Scale = Scale { x: 1.0, y: 1.0 };
    const ALL: View = View { x: (-1e300, 1e300), y: (-1e300, 1e300) };
    const BOX: View = View { x: (0.0, 10.0), y: (0.0, 10.0) };

    #[test]
    fn culling_keeps_what_is_seen_and_drops_long_stretches_outside() {
        // 0 .. 1000 along x at y = 5: only 0 .. 10 is in view
        let run: Vec<[f64; 2]> = (0..=1000).map(|i| [i as f64, 5.0]).collect();
        let out = cull(&run, &BOX);
        // Everything inside, its neighbour outside, and the end of the run
        assert_eq!(out.len(), 13, "{out:?}");
        assert_eq!(&out[..12], &run[..12]);
        assert_eq!(out[12], [1000.0, 5.0]);
        // A view in the middle keeps a neighbour and an end on each side
        let mid = View { x: (500.0, 510.0), y: (0.0, 10.0) };
        let out = cull(&run, &mid);
        assert_eq!(out.len(), 15, "{out:?}");
        assert_eq!((out[0], out[1], out[13], out[14]), ([0.0, 5.0], [499.0, 5.0], [511.0, 5.0], [1000.0, 5.0]));
    }

    #[test]
    fn culling_never_cuts_a_corner() {
        // Left of the view, then above it: the line from the last point on
        // the left to the first one above crosses the view's corner area,
        // so neither end of it may go
        let run = [[-5.0, 1.0], [-5.0, 2.0], [-1.0, 9.0], [1.0, 11.0], [5.0, 12.0], [6.0, 12.0], [7.0, 12.0]];
        let out = cull(&run, &BOX);
        assert!(out.contains(&[-1.0, 9.0]) && out.contains(&[1.0, 11.0]), "{out:?}");
        // Points left AND above, between a stretch on the left and one
        // above: dropping them all would join left to above across the view
        let run = [[-1.0, 5.0], [-1.0, 11.0], [-2.0, 12.0], [-1.0, 11.5], [5.0, 11.0], [6.0, 11.0]];
        let out = cull(&run, &BOX);
        for w in out.windows(2) {
            assert!(BOX.sides(&w[0]) & BOX.sides(&w[1]) != 0, "{:?} -> {:?} may cross the view", w[0], w[1]);
        }
        // A line crossing the view between two points outside it is kept
        let run = [[-9.0, 5.0], [-8.0, 5.0], [20.0, 5.0], [21.0, 5.0]];
        assert_eq!(cull(&run, &BOX), run);
        // Short runs are left alone
        assert_eq!(cull(&run[..1], &BOX), &run[..1]);
        assert!(cull(&[], &BOX).is_empty());
    }

    #[test]
    fn views_grow_and_compare() {
        let grown = BOX.expanded(0.25);
        assert_eq!(grown, View { x: (-2.5, 12.5), y: (-2.5, 12.5) });
        assert!(grown.contains_view(&BOX) && !BOX.contains_view(&grown));
        assert!(BOX.is_valid());
        assert!(!View { x: (1.0, 1.0), y: (0.0, 1.0) }.is_valid());
        assert!(!View { x: (0.0, f64::INFINITY), y: (0.0, 1.0) }.is_valid());
        assert!(!View { x: (f64::NAN, 1.0), y: (0.0, 1.0) }.is_valid());
    }

    /// (min y, max y) of the points in pixel column `c`
    fn column_range(points: &[[f64; 2]], c: f64) -> Option<(f64, f64)> {
        let ys: Vec<f64> = points.iter().filter(|p| p[0].floor() == c).map(|p| p[1]).collect();
        let lo = ys.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (!ys.is_empty()).then_some((lo, hi))
    }

    #[test]
    fn a_reduced_line_covers_the_same_pixels() {
        // 100 points per pixel column, a different wobble in each
        let run: Vec<[f64; 2]> = (0..5000)
            .map(|i| [i as f64 * 0.01, ((i * 7919) % 1000) as f64 - (i / 100) as f64])
            .collect();
        let out = decimate_line(&run, true, ONE, 1.0);
        assert!(out.len() <= 4 * 50, "{} points", out.len());
        for c in 0..50 {
            assert_eq!(column_range(&out, c as f64), column_range(&run, c as f64), "column {c}");
        }
        // Row order is kept, and the line starts and ends where the data does
        assert!(out.windows(2).all(|w| w[0][0] <= w[1][0]));
        assert_eq!((out[0], *out.last().unwrap()), (run[0], *run.last().unwrap()));
    }

    #[test]
    fn points_already_apart_are_all_kept() {
        let run: Vec<[f64; 2]> = (0..100).map(|i| [i as f64 * 3.0, (i % 7) as f64]).collect();
        assert_eq!(decimate_line(&run, true, ONE, 1.0), run);
        // More device pixels per point: finer columns
        let run: Vec<[f64; 2]> = (0..100).map(|i| [i as f64 * 0.5, (i % 7) as f64]).collect();
        assert_eq!(decimate_line(&run, true, ONE, 2.0), run);
        assert!(decimate_line(&run, true, ONE, 1.0).len() <= run.len());
    }

    #[test]
    fn a_pan_does_not_change_which_points_are_kept() {
        let run: Vec<[f64; 2]> = (0..3000).map(|i| [i as f64 * 0.013, ((i * 31) % 97) as f64]).collect();
        let whole = decimate_line(&run, true, ONE, 1.0);
        // The same rows minus some that scrolled out on the left
        let tail = decimate_line(&run[1000..], true, ONE, 1.0);
        let from = whole.iter().position(|p| *p == tail[1]).expect("kept in both");
        assert_eq!(&whole[from..], &tail[1..]);
    }

    #[test]
    fn an_unsorted_run_keeps_its_path_and_its_end() {
        // Up the left side, across, and back to the start pixel
        let mut run: Vec<[f64; 2]> = (0..1000).map(|i| [0.2, i as f64 * 0.01]).collect();
        run.extend((0..1000).map(|i| [i as f64 * 0.01, 10.0]));
        run.push([0.3, 0.4]);
        let out = decimate_line(&run, false, ONE, 1.0);
        assert!(out.len() < 40, "{} points", out.len());
        assert_eq!(out[0], run[0]);
        assert_eq!(*out.last().unwrap(), [0.3, 0.4]);
        // Every pixel the path visits is still visited
        let cells = |v: &[[f64; 2]]| -> std::collections::BTreeSet<(i64, i64)> {
            v.iter().map(|p| (p[0].floor() as i64, p[1].floor() as i64)).collect()
        };
        assert_eq!(cells(&out), cells(&run));
    }

    fn marked(run: &[[f64; 2]], sorted: bool, scale: Scale, view: &View) -> Vec<[f64; 2]> {
        let mut out = Vec::new();
        sparse_markers(run, sorted, scale, 8.0, 0.0, view, &mut out);
        out
    }

    fn is_subset(small: &[[f64; 2]], big: &[[f64; 2]]) -> bool {
        small.iter().all(|p| big.contains(p))
    }

    /// 20 000 rows, 0.05 screen points apart at scale 1, a noisy wave some
    /// 300 points tall
    fn dense() -> Vec<[f64; 2]> {
        (0..20_000usize)
            .map(|i| {
                let x = i as f64 * 0.05;
                [x, (x * 0.02).sin() * 150.0 + ((i * 7919) % 101) as f64 * 0.3]
            })
            .collect()
    }

    /// The same rows as a path whose x goes back and forth
    fn path() -> Vec<[f64; 2]> {
        dense().iter().map(|p| [(p[0] * 0.05).sin() * 400.0, p[1] + p[0] * 0.1]).collect()
    }

    #[test]
    fn points_with_room_are_all_marked() {
        let wide: Vec<[f64; 2]> = (0..50).map(|i| [i as f64 * 9.0, (i % 3) as f64]).collect();
        assert_eq!(marked(&wide, true, ONE, &ALL), wide);
        assert_eq!(marked(&wide, false, ONE, &ALL), wide);
        // A lone point, and markers that take no room
        assert_eq!(marked(&[[5.0, 5.0]], true, ONE, &ALL), [[5.0, 5.0]]);
        let mut out = Vec::new();
        sparse_markers(&dense(), true, ONE, 0.0, 0.0, &BOX, &mut out);
        assert_eq!(out.len(), dense().iter().filter(|p| BOX.contains(p)).count());
    }

    #[test]
    fn crowded_points_are_thinned_but_never_all_hidden() {
        // Evenly spaced and far too close: the old rule hid every marker
        let flat: Vec<[f64; 2]> = (0..10_000).map(|i| [i as f64 * 0.1, 3.0]).collect();
        let out = marked(&flat, true, ONE, &ALL);
        // One per cell, cells 8 .. 16 screen points wide over 1000 points
        assert!((62..=126).contains(&out.len()), "{}", out.len());
        let widest = out.windows(2).map(|w| w[1][0] - w[0][0]).fold(0.0, f64::max);
        assert!(widest <= 16.0, "gap {widest}");
        // A spike in it has a cell to itself and keeps its marker
        let mut spiky = flat.clone();
        spiky[5000][1] = 500.0;
        assert!(marked(&spiky, true, ONE, &ALL).contains(&[500.0, 500.0]));
        // A band of noise stays a band: every cell the data touches is marked
        let out = marked(&dense(), true, ONE, &ALL);
        assert!(out.len() > 300 && out.len() < dense().len() / 4, "{}", out.len());
    }

    #[test]
    fn sorted_and_unsorted_bookkeeping_agree() {
        assert_eq!(marked(&dense(), true, ONE, &ALL), marked(&dense(), false, ONE, &ALL));
    }

    #[test]
    fn zooming_in_only_adds_markers() {
        for (run, sorted) in [(dense(), true), (path(), false)] {
            let mut before = marked(&run, sorted, ONE, &ALL);
            for zoom in [1.3, 1.9, 2.0, 3.7, 8.0, 30.0, 200.0] {
                let now = marked(&run, sorted, Scale { x: zoom, y: zoom }, &ALL);
                assert!(is_subset(&before, &now), "zoom {zoom}");
                assert!(now.len() >= before.len());
                before = now;
            }
            // Far enough in, (nearly) every point has a cell to itself
            let close = marked(&run, sorted, Scale { x: 500.0, y: 500.0 }, &ALL).len();
            assert!(close * 100 >= run.len() * 99, "{close}");
        }
        // One axis alone (the wheel over a linked x axis) as well
        let run = dense();
        let wide = marked(&run, true, Scale { x: 5.0, y: 1.0 }, &ALL);
        assert!(is_subset(&marked(&run, true, ONE, &ALL), &wide));
    }

    #[test]
    fn a_pan_keeps_the_markers_where_they_are() {
        for (run, sorted) in [(dense(), true), (path(), false)] {
            let all = marked(&run, sorted, ONE, &ALL);
            for view in [
                View { x: (100.0, 400.0), y: (-200.0, 200.0) },
                View { x: (133.7, 433.7), y: (-180.3, 219.7) },
                View { x: (-50.0, 20.0), y: (0.0, 90.0) },
            ] {
                let want: Vec<[f64; 2]> = all.iter().copied().filter(|p| view.contains(p)).collect();
                assert_eq!(marked(&run, sorted, ONE, &view), want, "{view:?}");
            }
        }
    }

    #[test]
    fn appended_rows_do_not_move_earlier_markers() {
        for (run, sorted) in [(dense(), true), (path(), false)] {
            for n in [5000, 5001, 5002, 5137, 12_000] {
                let old = marked(&run[..n], sorted, ONE, &ALL);
                let new = marked(&run, sorted, ONE, &ALL);
                // Of the rows that were there, the same ones are marked: only
                // the row that was last may lose the room it had at the end
                let last = run[n - 1];
                let new_of_old: Vec<[f64; 2]> =
                    new.iter().copied().filter(|p| run[..n].contains(p)).collect();
                let old_kept: Vec<[f64; 2]> =
                    old.iter().copied().filter(|p| *p != last || new.contains(p)).collect();
                assert_eq!(new_of_old, old_kept, "{n} rows");
            }
        }
    }

    #[test]
    fn rows_dropped_from_the_front_do_not_shift_the_markers() {
        for (run, sorted) in [(dense(), true), (path(), false)] {
            let all = marked(&run, sorted, ONE, &ALL);
            for cut in [1, 2, 77, 3000, 3001] {
                let rest = marked(&run[cut..], sorted, ONE, &ALL);
                // Every marker on a remaining row stays ...
                let stay: Vec<[f64; 2]> = all.iter().copied().filter(|p| run[cut..].contains(p)).collect();
                assert!(is_subset(&stay, &rest), "cut {cut}");
                // ... and a marker appears only in a cell whose marked row
                // was dropped (or on the row that is now first)
                let gone = all.len() - stay.len();
                assert!(rest.len() - stay.len() <= gone + 1, "cut {cut}: {} new, {gone} gone", rest.len() - stay.len());
            }
        }
    }

    #[test]
    fn the_x_origin_does_not_matter() {
        // The same rows drawn 4096 to the right, as when the view's offset
        // changes: the same rows are marked
        let run = dense();
        let moved: Vec<[f64; 2]> = run.iter().map(|p| [p[0] + 4096.0, p[1]]).collect();
        let mut out = Vec::new();
        sparse_markers(&moved, true, ONE, 8.0, 4096.0, &ALL, &mut out);
        let rows = |all: &[[f64; 2]], some: &[[f64; 2]]| -> Vec<usize> {
            some.iter().map(|p| all.iter().position(|q| q == p).unwrap()).collect()
        };
        assert_eq!(rows(&moved, &out), rows(&run, &marked(&run, true, ONE, &ALL)));
    }

    #[test]
    fn a_vertical_stretch_is_marked_along_its_height() {
        // Same x, 1 apart in y: one marker per cell up the line
        let run: Vec<[f64; 2]> = (0..400).map(|i| [3.0, i as f64]).collect();
        for sorted in [true, false] {
            let out = marked(&run, sorted, ONE, &ALL);
            assert!((25..=50).contains(&out.len()), "{}", out.len());
        }
    }

    #[test]
    fn scales_within_a_percent_count_as_the_same() {
        let s = Scale { x: 100.0, y: 0.5 };
        assert!(s.close_to(Scale { x: 100.5, y: 0.5 }));
        assert!(!s.close_to(Scale { x: 103.0, y: 0.5 }));
        assert!(!s.close_to(Scale { x: 100.0, y: 0.25 }));
    }
}
