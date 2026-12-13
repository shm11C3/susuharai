//! Squarified treemap layout (Bruls, Huizing, van Wijk 2000).
//!
//! UI-independent: the GUI only draws the rectangles computed here.

use crate::format::approx_f64;

/// An axis-aligned rectangle; `x` and `y` are the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

impl Rect {
    /// A rectangle with its top-left corner at (`x`, `y`).
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// Width times height.
    pub fn area(&self) -> f64 {
        self.w * self.h
    }
}

/// Whether a row is the last one, which takes all remaining space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Inner,
    Last,
}

/// Lays out `weights` inside `area`.
///
/// `weights` must be sorted largest first (scan results already are).
/// Returns one rectangle per weight, in the same order; a zero weight gets a
/// zero-sized rectangle.
pub fn squarify(weights: &[u64], area: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::new(area.x, area.y, 0.0, 0.0); weights.len()];
    let total: u64 = weights.iter().sum();
    if total == 0 || area.area() <= 0.0 {
        return out;
    }
    let scale = area.area() / approx_f64(total);
    let items: Vec<(usize, f64)> = weights
        .iter()
        .enumerate()
        .filter(|(_, w)| **w > 0)
        .map(|(i, w)| (i, approx_f64(*w) * scale))
        .collect();

    let mut free = area;
    let mut start = 0;
    while start < items.len() {
        let side = free.w.min(free.h);
        let mut end = start + 1;
        let mut best = worst_ratio(&items[start..end], side);
        while end < items.len() {
            let next = worst_ratio(&items[start..=end], side);
            if next > best {
                break;
            }
            best = next;
            end += 1;
        }
        let row = if end == items.len() {
            Row::Last
        } else {
            Row::Inner
        };
        free = lay_row(&items[start..end], free, row, &mut out);
        start = end;
    }
    out
}

/// Worst aspect ratio of a row laid along a side of length `side`.
fn worst_ratio(row: &[(usize, f64)], side: f64) -> f64 {
    let sum: f64 = row.iter().map(|(_, v)| v).sum();
    let (min, max) = row.iter().fold((f64::MAX, 0.0_f64), |(lo, hi), (_, v)| {
        (lo.min(*v), hi.max(*v))
    });
    let (s2, side2) = (sum * sum, side * side);
    (side2 * max / s2).max(s2 / (side2 * min))
}

/// Places one row along the shorter side of `free` and returns what is left.
///
/// The last row takes all remaining space and the last item of each row ends
/// exactly at the edge, so floating-point rounding never leaves a gap.
fn lay_row(row: &[(usize, f64)], free: Rect, kind: Row, out: &mut [Rect]) -> Rect {
    let sum: f64 = row.iter().map(|(_, v)| v).sum();
    let n = row.len();
    if free.w >= free.h {
        let width = if kind == Row::Last {
            free.w
        } else {
            sum / free.h
        };
        let mut y = free.y;
        for (k, &(i, v)) in row.iter().enumerate() {
            let h = if k + 1 == n {
                free.y + free.h - y
            } else {
                v / width
            };
            out[i] = Rect::new(free.x, y, width, h);
            y += h;
        }
        Rect::new(free.x + width, free.y, free.w - width, free.h)
    } else {
        let height = if kind == Row::Last {
            free.h
        } else {
            sum / free.w
        };
        let mut x = free.x;
        for (k, &(i, v)) in row.iter().enumerate() {
            let w = if k + 1 == n {
                free.x + free.w - x
            } else {
                v / height
            };
            out[i] = Rect::new(x, free.y, w, height);
            x += w;
        }
        Rect::new(free.x, free.y + height, free.w, free.h - height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::ratio;

    const EPS: f64 = 1e-6;

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x + EPS < b.x + b.w
            && b.x + EPS < a.x + a.w
            && a.y + EPS < b.y + b.h
            && b.y + EPS < a.y + a.h
    }

    #[test]
    fn single_weight_fills_the_area() {
        let area = Rect::new(10.0, 20.0, 300.0, 200.0);
        assert_eq!(squarify(&[42], area), [area]);
    }

    #[test]
    fn empty_input_gives_no_rectangles() {
        assert_eq!(squarify(&[], Rect::new(0.0, 0.0, 100.0, 100.0)), []);
    }

    #[test]
    fn areas_are_proportional_and_stay_inside_without_overlap() {
        let weights = [600, 600, 400, 400, 300, 200, 200, 100, 50, 10];
        let area = Rect::new(0.0, 0.0, 600.0, 400.0);
        let rects = squarify(&weights, area);
        let total: u64 = weights.iter().sum();

        assert_eq!(rects.len(), weights.len());
        for (r, w) in rects.iter().zip(weights) {
            let expected = area.area() * ratio(w, total);
            assert!((r.area() - expected).abs() < 1e-3, "{r:?} vs {expected}");
            assert!(r.x >= -EPS && r.y >= -EPS, "{r:?} starts outside");
            assert!(
                r.x + r.w <= area.w + EPS && r.y + r.h <= area.h + EPS,
                "{r:?} ends outside"
            );
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!overlap(a, b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn equal_weights_in_a_square_become_squares() {
        let rects = squarify(&[1, 1, 1, 1], Rect::new(0.0, 0.0, 100.0, 100.0));
        for r in rects {
            assert!(
                (r.w - 50.0).abs() < EPS && (r.h - 50.0).abs() < EPS,
                "{r:?}"
            );
        }
    }

    #[test]
    fn zero_weights_get_zero_area() {
        let rects = squarify(&[10, 0, 0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert_eq!(rects.len(), 3);
        assert!((rects[0].area() - 100.0).abs() < EPS, "{:?}", rects[0]);
        assert!(rects[1].area().abs() < EPS, "{:?}", rects[1]);
        assert!(rects[2].area().abs() < EPS, "{:?}", rects[2]);
    }
}
