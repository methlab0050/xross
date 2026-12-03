//! Splaying a workspace's windows apart for the overview, so each one can be seen.
//!
//! Windows go into rows, keeping their rough on-screen order: top to bottom by
//! centre, then left to right within each row. The number of rows is whichever shows
//! the most window area. Windows are only ever shrunk, never enlarged, each row is
//! centred, and the rows together are centred in the area. A lone window stays where
//! it is.

use smithay::utils::{Logical, Rectangle, Size};

type Rect = Rectangle<f64, Logical>;

/// Where each of `frames` (window frames, title bar included) goes inside `area`, in
/// the same order, with at least `gap` between them.
pub fn splay(frames: &[Rect], area: Rect, gap: f64) -> Vec<Rect> {
    let n = frames.len();
    if n <= 1 {
        return frames.to_vec();
    }
    let fit = |f: &Rect, cell: Size<f64, Logical>| (cell.w / f.size.w).min(cell.h / f.size.h).min(1.0);

    // Pick the row count that shows the most window area.
    let mut best = (1, f64::MIN);
    for rows in 1..=n {
        let cols = n.div_ceil(rows);
        let cell = Size::from((
            (area.size.w - gap * (cols - 1) as f64) / cols as f64,
            (area.size.h - gap * (rows - 1) as f64) / rows as f64,
        ));
        if cell.w <= 0.0 || cell.h <= 0.0 {
            continue;
        }
        let shown: f64 = frames.iter().map(|f| fit(f, cell).powi(2) * f.size.w * f.size.h).sum();
        if shown > best.1 + 1e-6 {
            best = (rows, shown);
        }
    }
    let rows = best.0;
    let cols = n.div_ceil(rows);
    let cell = Size::from((
        ((area.size.w - gap * (cols - 1) as f64) / cols as f64).max(1.0),
        ((area.size.h - gap * (rows - 1) as f64) / rows as f64).max(1.0),
    ));

    // Rows by vertical position, then each row left to right.
    let center = |f: &Rect| (f.loc.x + f.size.w / 2.0, f.loc.y + f.size.h / 2.0);
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| center(&frames[a]).1.total_cmp(&center(&frames[b]).1));
    let mut grid: Vec<Vec<usize>> = order.chunks(cols).map(<[usize]>::to_vec).collect();
    for row in &mut grid {
        row.sort_by(|&a, &b| center(&frames[a]).0.total_cmp(&center(&frames[b]).0));
    }

    let sized = |i: usize| frames[i].size.upscale(fit(&frames[i], cell));
    let row_h: Vec<f64> = grid.iter().map(|r| r.iter().map(|&i| sized(i).h).fold(0.0, f64::max)).collect();
    let total_h = row_h.iter().sum::<f64>() + gap * (grid.len() - 1) as f64;
    let mut out = frames.to_vec();
    let mut y = area.loc.y + (area.size.h - total_h) / 2.0;
    for (row, h) in grid.iter().zip(&row_h) {
        let total_w = row.iter().map(|&i| sized(i).w).sum::<f64>() + gap * (row.len() - 1) as f64;
        let mut x = area.loc.x + (area.size.w - total_w) / 2.0;
        for &i in row {
            let s = sized(i);
            out[i] = Rectangle::new((x, y + (h - s.h) / 2.0).into(), s);
            x += s.w + gap;
        }
        y += h + gap;
    }
    out
}

/// `a` moved `t` of the way to `b` (0 = `a`, 1 = `b`).
pub fn lerp(a: Rect, b: Rect, t: f64) -> Rect {
    let l = |x: f64, y: f64| x + (y - x) * t;
    Rectangle::new(
        (l(a.loc.x, b.loc.x), l(a.loc.y, b.loc.y)).into(),
        (l(a.size.w, b.size.w), l(a.size.h, b.size.h)).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.loc.x < b.loc.x + b.size.w
            && b.loc.x < a.loc.x + a.size.w
            && a.loc.y < b.loc.y + b.size.h
            && b.loc.y < a.loc.y + a.size.h
    }

    #[test]
    fn lone_window_stays() {
        let f = [r(100.0, 100.0, 800.0, 600.0)];
        assert_eq!(splay(&f, r(0.0, 0.0, 1920.0, 1080.0), 40.0), f.to_vec());
    }

    #[test]
    fn stacked_windows_come_apart_inside_the_area() {
        let area = r(0.0, 0.0, 1920.0, 1080.0);
        // Three maximized windows on top of each other.
        let f = [r(0.0, 0.0, 1920.0, 1080.0); 3];
        let out = splay(&f, area, 40.0);
        for (i, a) in out.iter().enumerate() {
            assert!(area.contains_rect(*a), "{a:?} leaves the area");
            assert!(a.size.w < 1920.0, "shrunk");
            for b in &out[i + 1..] {
                assert!(!overlap(a, b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn never_enlarges_and_keeps_left_right_order() {
        let area = r(0.0, 0.0, 1920.0, 1080.0);
        let f = [r(1200.0, 300.0, 300.0, 200.0), r(100.0, 320.0, 300.0, 200.0)];
        let out = splay(&f, area, 40.0);
        assert_eq!(out[0].size, f[0].size);
        assert_eq!(out[1].size, f[1].size);
        assert!(out[1].loc.x < out[0].loc.x, "the left window stays on the left");
        assert_eq!(out[0].loc.y, out[1].loc.y, "one row");
    }

    #[test]
    fn many_windows_never_overlap() {
        let area = r(50.0, 50.0, 1820.0, 980.0);
        for n in 2..12 {
            let f: Vec<Rect> =
                (0..n).map(|i| r(i as f64 * 37.0, i as f64 * 23.0, 900.0 + i as f64 * 10.0, 700.0)).collect();
            let out = splay(&f, area, 40.0);
            for (i, a) in out.iter().enumerate() {
                assert!(area.contains_rect(*a), "n={n}: {a:?} leaves the area");
                for b in &out[i + 1..] {
                    assert!(!overlap(a, b), "n={n}: {a:?} overlaps {b:?}");
                }
            }
        }
    }

    #[test]
    fn lerp_ends() {
        let (a, b) = (r(0.0, 0.0, 10.0, 10.0), r(10.0, 20.0, 30.0, 40.0));
        assert_eq!(lerp(a, b, 0.0), a);
        assert_eq!(lerp(a, b, 1.0), b);
        assert_eq!(lerp(a, b, 0.5), r(5.0, 10.0, 20.0, 25.0));
    }
}
