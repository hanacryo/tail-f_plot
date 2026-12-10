//! Grid lines of a logarithmic Y axis.
//!
//! The log scale plots log10(y) on an ordinary axis, and the ordinary grid
//! divides that axis into equal steps: between 1 and 10 its lines sit at
//! 1.26, 1.58, 2.0, ... — evenly spaced, like a linear grid. A logarithmic
//! grid has its lines at round values (2, 3, ... 9 between 1 and 10),
//! crowding toward the next power of ten.
//!
//! `marks` gives each line a `step_size`, which is what egui_plot draws by:
//! a line (and its label) is shown only when `step_size` is more than a few
//! pixels, and stronger the larger it is. A power of ten gets 1 (a whole
//! decade), and 10 or 100 where the exponent is a multiple of that, so a
//! view of many decades thins to every 10th. A line in between gets the
//! distance to the line above it: 2 and 3 show long before 8 and 9, which
//! are the first to fade when zooming out.

use egui_plot::{GridInput, GridMark};

/// Lines of one level within one decade above which the level is not drawn
/// (it would be denser than the screen anyway)
const MAX_PER_LEVEL: f64 = 400.0;
/// Finest subdivision of a decade: steps of 10^-12 of its start (the limit
/// of what an f64 tells apart is near 10^-15)
const MAX_LEVEL: i32 = 12;

/// Grid marks of a log10 axis showing `input.bounds` (in log10 units).
pub fn marks(input: GridInput) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    let min_step = input.base_step_size;
    if !(lo.is_finite() && hi.is_finite() && lo < hi && min_step > 0.0) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let first = lo.floor() as i64;
    let last = hi.ceil() as i64;

    // Powers of ten: step 100, 10 or 1 by the largest of those that divides
    // the exponent. A stride too close to show is left out up front, which
    // also bounds the count: the view can span hundreds of decades.
    for stride in [100i64, 10, 1] {
        if (stride as f64) < min_step {
            continue;
        }
        let mut n = first.div_euclid(stride) * stride;
        while n <= last {
            // A multiple of the next stride up is that stride's mark
            let coarser = stride < 100 && n.rem_euclid(stride * 10) == 0;
            if !coarser && (lo..=hi).contains(&(n as f64)) {
                out.push(GridMark { value: n as f64, step_size: stride as f64 });
            }
            n += stride;
        }
    }

    // Between the powers of ten: within the decade starting at 10^n, level L
    // has the multiples of 10^(n-L) — 2..9 times 10^n at level 0, then
    // 1.1, 1.2, ... and so on, as far as the zoom shows them.
    if 1.0 < min_step {
        return out;
    }
    for n in first..last {
        let decade = n as f64;
        // The part of this decade in view, as a multiple of its start (1..10)
        let from = 10f64.powf((lo - decade).max(0.0));
        let to = 10f64.powf((hi - decade).min(1.0));
        if from >= to {
            continue;
        }
        for level in 0..=MAX_LEVEL {
            let step = 10f64.powi(-level);
            // The widest gap this level has in view is at the low end
            if (1.0 + step / from).log10() < min_step {
                break;
            }
            // 10^log10(5) is 5.000000000000001: a line on the very edge of
            // the view is not lost to that
            let k_from = (from / step * (1.0 - 1e-9)).ceil();
            let k_to = (to / step * (1.0 + 1e-9)).floor();
            if k_to - k_from > MAX_PER_LEVEL {
                // Too many to be told apart; finer levels are denser still
                break;
            }
            let mut k = k_from;
            while k <= k_to {
                // Multiples of 10 belong to the level above, and 1 x 10^n
                // is the power of ten itself
                if k % 10.0 != 0.0 && !(level == 0 && k == 1.0) {
                    let m = k * step;
                    let gap = (1.0 + step / m).log10();
                    if gap >= min_step {
                        out.push(GridMark { value: decade + m.log10(), step_size: gap });
                    }
                }
                k += 1.0;
            }
        }
    }
    out
}

/// Digits after the decimal point that tell `mark` from its neighbours when
/// its value is written as m x 10^n: 0 for 2 x 10^n, 1 for 1.1 x 10^n ...
pub fn decimals(mark: &GridMark) -> usize {
    if mark.step_size >= 1.0 {
        return 0;
    }
    // step_size = log10(1 + step / m), m = the mark's multiple of 10^n
    let m = 10f64.powf(mark.value - mark.value.floor());
    let step = m * (10f64.powf(mark.step_size) - 1.0);
    if step <= 0.0 || step.is_nan() {
        return 0;
    }
    (-step.log10()).round().clamp(0.0, MAX_LEVEL as f64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_get_the_digits_of_their_subdivision() {
        let all = |lo: f64, hi: f64, step| marks(GridInput { bounds: (lo, hi), base_step_size: step });
        let digits = |ms: &[GridMark], real: f64| {
            let m = ms.iter().find(|m| (10f64.powf(m.value) - real).abs() < real * 1e-9).unwrap();
            decimals(m)
        };
        let ms = all(0.0, 2.0, 0.001);
        assert_eq!(digits(&ms, 10.0), 0);
        assert_eq!(digits(&ms, 2.0), 0);
        assert_eq!(digits(&ms, 90.0), 0);
        assert_eq!(digits(&ms, 1.1), 1);
        assert_eq!(digits(&ms, 95.0), 1);
        let ms = all(1.2f64.log10(), 1.25f64.log10(), 0.0001);
        assert_eq!(digits(&ms, 1.23), 2);
        assert_eq!(digits(&ms, 1.234), 3);
        assert_eq!(digits(&ms, 0.001234 * 1000.0), 3);
    }

    /// Real values (10^value) of the marks, rounded to 6 digits, ascending,
    /// with their step sizes
    fn real(lo: f64, hi: f64, min_step: f64) -> Vec<(f64, f64)> {
        let mut v: Vec<(f64, f64)> = marks(GridInput { bounds: (lo, hi), base_step_size: min_step })
            .into_iter()
            .map(|m| {
                let r = 10f64.powf(m.value);
                let digits = 10f64.powf(5.0 - r.log10().floor());
                ((r * digits).round() / digits, m.step_size)
            })
            .collect();
        v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        v
    }

    fn values(lo: f64, hi: f64, min_step: f64) -> Vec<f64> {
        real(lo, hi, min_step).into_iter().map(|m| m.0).collect()
    }

    #[test]
    fn a_few_decades_have_lines_at_round_values() {
        // 1 .. 100, a decade some 200 pixels tall (8 px = 0.04)
        let v = values(0.0, 2.0, 0.04);
        assert!(v.starts_with(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 20.0, 30.0]), "{v:?}");
        assert_eq!(*v.last().unwrap(), 100.0);
        // Not the equal steps of a linear grid on log10(y)
        assert!(!v.contains(&1.25893) && !v.contains(&1.58489));
        // Powers of ten are the strongest lines; 2 is stronger than 9
        let m = real(0.0, 2.0, 0.04);
        let step = |value: f64| m.iter().find(|m| m.0 == value).unwrap().1;
        assert_eq!(step(10.0), 1.0);
        // 10^0: the exponent is a multiple of 100, as 10^100 would be
        assert_eq!(step(1.0), 100.0);
        assert!(step(2.0) > step(9.0) && step(9.0) < 1.0);
        assert!((step(2.0) - (3.0f64 / 2.0).log10()).abs() < 1e-12);
    }

    #[test]
    fn zooming_out_drops_the_crowded_lines_first() {
        // A decade 30 pixels tall: 8 px = 0.27 of it. Only 2 has room (the
        // gap to 3 is 0.176, to 2 from 1 is 0.301)
        let v = values(0.0, 3.0, 0.2);
        assert_eq!(v, [1.0, 10.0, 100.0, 1000.0]);
        let v = values(0.0, 3.0, 0.15);
        assert_eq!(v, [1.0, 2.0, 10.0, 20.0, 100.0, 200.0, 1000.0]);
        // Many decades: every power of ten while it has room, then every 10th
        let v = values(-30.0, 30.0, 0.5);
        assert_eq!(v.len(), 61);
        let m = marks(GridInput { bounds: (-30.0, 30.0), base_step_size: 2.0 });
        let exps: Vec<f64> = m.iter().map(|m| m.value).collect();
        assert_eq!(exps.len(), 7, "{exps:?}");
        assert!(m.iter().all(|m| m.step_size >= 10.0));
        // The whole f64 range does not make thousands of marks
        let m = marks(GridInput { bounds: (-308.0, 308.0), base_step_size: 20.0 });
        assert!(m.len() <= 7, "{}", m.len());
    }

    #[test]
    fn zooming_into_a_decade_subdivides_it() {
        // 1 .. 2 over the whole height
        let v = values(0.0, 2f64.log10(), 0.005);
        assert!(v.starts_with(&[1.0, 1.1, 1.2, 1.3]), "{v:?}");
        assert_eq!(*v.last().unwrap(), 2.0);
        // 1.20 .. 1.25: hundredths, and thousandths where they have room
        let v = values(1.2f64.log10(), 1.25f64.log10(), 0.0003);
        assert!(v.contains(&1.21) && v.contains(&1.24), "{v:?}");
        assert!(v.contains(&1.201) && v.contains(&1.249), "{v:?}");
        // Far inside: still a handful of lines, never thousands
        let v = values(1.2345f64.log10(), 1.2346f64.log10(), 1e-6);
        assert!(!v.is_empty() && v.len() < 500, "{}", v.len());
    }

    #[test]
    fn views_below_one_and_across_decades_work_the_same() {
        // 0.001 .. 0.1
        let v = values(-3.0, -1.0, 0.04);
        assert!(v.starts_with(&[0.001, 0.002, 0.003]), "{v:?}");
        assert!(v.contains(&0.01) && v.contains(&0.05) && v.contains(&0.1));
        // A view from 5 to 30 has both decades' lines, none outside it
        let v = values(5f64.log10(), 30f64.log10(), 0.005);
        assert!(v.iter().all(|&x| (5.0..=30.0).contains(&x)), "{v:?}");
        for want in [5.0, 6.0, 9.0, 10.0, 20.0, 30.0, 11.0, 5.5] {
            assert!(v.contains(&want), "{want} in {v:?}");
        }
    }

    #[test]
    fn degenerate_views_have_no_marks() {
        let none = |lo, hi, step| marks(GridInput { bounds: (lo, hi), base_step_size: step }).is_empty();
        assert!(none(1.0, 1.0, 0.1));
        assert!(none(2.0, 1.0, 0.1));
        assert!(none(f64::NAN, 1.0, 0.1));
        assert!(none(0.0, f64::INFINITY, 0.1));
        assert!(none(0.0, 1.0, 0.0));
    }
}
