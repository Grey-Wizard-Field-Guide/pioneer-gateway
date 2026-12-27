//! Lines drawn around things: the shortest way from one point to another that crosses none of the
//! boxes it is given (desks, block names, the middle, door marks, the boxes beside the room), by
//! the corners of those boxes; and where a label goes on such a line. Plain geometry, in pixels.

/// A box: (left, top, right, bottom).
pub type Rect = (f64, f64, f64, f64);

/// Two boxes overlap.
pub fn overlap(a: Rect, b: Rect) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

fn inside(p: (f64, f64), r: Rect) -> bool {
    p.0 > r.0 && p.0 < r.2 && p.1 > r.1 && p.1 < r.3
}

/// The segment from `p` to `q` passes through the inside of `r` (touching an edge does not count).
pub fn crosses(p: (f64, f64), q: (f64, f64), r: Rect) -> bool {
    let e = 1e-6;
    let (l, t, rr, b) = (r.0 + e, r.1 + e, r.2 - e, r.3 - e);
    if l >= rr || t >= b {
        return false;
    }
    // Liang–Barsky: clip the segment to the box; it crosses when something is left
    let (dx, dy) = (q.0 - p.0, q.1 - p.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (pp, qq) in [(-dx, p.0 - l), (dx, rr - p.0), (-dy, p.1 - t), (dy, b - p.1)] {
        if pp.abs() < 1e-12 {
            if qq < 0.0 {
                return false;
            }
        } else {
            let u = qq / pp;
            if pp < 0.0 {
                t0 = t0.max(u);
            } else {
                t1 = t1.min(u);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    t1 - t0 > 1e-9
}

/// The boxes to keep clear of, each grown by a margin, with the corners a line may turn at.
pub struct Router {
    boxes: Vec<Rect>,
    nodes: Vec<(f64, f64)>,
    near: Vec<Vec<(usize, f64)>>,
}

impl Router {
    /// `boxes` grown by `pad` each side; a line turns just outside their corners.
    pub fn new(boxes: &[Rect], pad: f64) -> Router {
        let boxes: Vec<Rect> = boxes.iter().map(|r| (r.0 - pad, r.1 - pad, r.2 + pad, r.3 + pad)).collect();
        let o = 0.75;
        let mut nodes = Vec::new();
        for r in &boxes {
            for p in [(r.0 - o, r.1 - o), (r.2 + o, r.1 - o), (r.2 + o, r.3 + o), (r.0 - o, r.3 + o)] {
                if !boxes.iter().any(|b| inside(p, *b)) {
                    nodes.push(p);
                }
            }
        }
        let n = nodes.len();
        let mut near = vec![Vec::new(); n];
        for i in 0..n {
            for j in i + 1..n {
                let (p, q) = (nodes[i], nodes[j]);
                if !boxes.iter().any(|b| crosses(p, q, *b)) {
                    let d = (q.0 - p.0).hypot(q.1 - p.1);
                    near[i].push((j, d));
                    near[j].push((i, d));
                }
            }
        }
        Router { boxes, nodes, near }
    }

    /// The shortest way from `a` to `b` around the boxes, as the points it turns at (`a` first, `b`
    /// last). A box holding `a` or `b` is not kept clear of (the line starts or ends in it). When
    /// no way exists, the straight line.
    pub fn route(&self, a: (f64, f64), b: (f64, f64)) -> Vec<(f64, f64)> {
        let skip: Vec<usize> = (0..self.boxes.len()).filter(|&i| inside(a, self.boxes[i]) || inside(b, self.boxes[i])).collect();
        let clear = |p: (f64, f64), q: (f64, f64)| self.boxes.iter().enumerate().all(|(i, r)| skip.contains(&i) || !crosses(p, q, *r));
        if clear(a, b) {
            return vec![a, b];
        }
        // Dijkstra over the corners, with a (start) and b (end) added
        let n = self.nodes.len();
        let (start, end) = (n, n + 1);
        let mut dist = vec![f64::INFINITY; n + 2];
        let mut prev = vec![usize::MAX; n + 2];
        let mut done = vec![false; n + 2];
        let to_end: Vec<Option<f64>> =
            self.nodes.iter().map(|&p| clear(p, b).then(|| (b.0 - p.0).hypot(b.1 - p.1))).collect();
        dist[start] = 0.0;
        loop {
            let mut u = usize::MAX;
            let mut best = f64::INFINITY;
            for (i, &d) in dist.iter().enumerate() {
                if !done[i] && d < best {
                    best = d;
                    u = i;
                }
            }
            if u == usize::MAX || u == end {
                break;
            }
            done[u] = true;
            let mut relax = |v: usize, w: f64| {
                if dist[u] + w < dist[v] {
                    dist[v] = dist[u] + w;
                    prev[v] = u;
                }
            };
            if u == start {
                for (i, &p) in self.nodes.iter().enumerate() {
                    if clear(a, p) {
                        relax(i, (p.0 - a.0).hypot(p.1 - a.1));
                    }
                }
            } else {
                for &(v, w) in &self.near[u] {
                    relax(v, w);
                }
                if let Some(w) = to_end[u] {
                    relax(end, w);
                }
            }
        }
        if !dist[end].is_finite() {
            return vec![a, b];
        }
        let mut out = vec![b];
        let mut k = prev[end];
        while k != start && k != usize::MAX {
            out.push(self.nodes[k]);
            k = prev[k];
        }
        out.push(a);
        out.reverse();
        out
    }
}

/// A line's points cut where it leaves the box `r` at its start (the line starts inside it).
pub fn leave_start(pts: &[(f64, f64)], r: Rect) -> Vec<(f64, f64)> {
    for i in 0..pts.len().saturating_sub(1) {
        let (p, q) = (pts[i], pts[i + 1]);
        if inside(q, r) {
            continue;
        }
        // where p→q leaves r
        let mut t = 1.0f64;
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        for (edge, d, from) in [(r.0, dx, p.0), (r.2, dx, p.0), (r.1, dy, p.1), (r.3, dy, p.1)] {
            if d.abs() > 1e-12 {
                let u = (edge - from) / d;
                if u > 0.0 && u < t {
                    let (x, y) = (p.0 + dx * u, p.1 + dy * u);
                    if x >= r.0 - 1e-6 && x <= r.2 + 1e-6 && y >= r.1 - 1e-6 && y <= r.3 + 1e-6 {
                        t = u;
                    }
                }
            }
        }
        let mut out = vec![(p.0 + dx * t, p.1 + dy * t)];
        out.extend_from_slice(&pts[i + 1..]);
        return out;
    }
    pts.to_vec()
}

/// A line's points cut where it enters the box `r` at its end.
pub fn enter_end(pts: &[(f64, f64)], r: Rect) -> Vec<(f64, f64)> {
    let rev: Vec<(f64, f64)> = pts.iter().rev().copied().collect();
    let mut out = leave_start(&rev, r);
    out.reverse();
    out
}

/// An SVG path through the points, its corners rounded (radius up to `r`).
pub fn rounded(pts: &[(f64, f64)], r: f64) -> String {
    if pts.is_empty() {
        return String::new();
    }
    let mut d = format!("M {:.1} {:.1}", pts[0].0, pts[0].1);
    for i in 1..pts.len() {
        let p = pts[i];
        if i + 1 < pts.len() {
            let (a, c) = (pts[i - 1], pts[i + 1]);
            let la = (p.0 - a.0).hypot(p.1 - a.1);
            let lc = (c.0 - p.0).hypot(c.1 - p.1);
            let k = r.min(la / 2.0).min(lc / 2.0);
            if k > 0.5 {
                let b0 = (p.0 - (p.0 - a.0) / la * k, p.1 - (p.1 - a.1) / la * k);
                let b1 = (p.0 + (c.0 - p.0) / lc * k, p.1 + (c.1 - p.1) / lc * k);
                d.push_str(&format!(" L {:.1} {:.1} Q {:.1} {:.1} {:.1} {:.1}", b0.0, b0.1, p.0, p.1, b1.0, b1.1));
                continue;
            }
        }
        d.push_str(&format!(" L {:.1} {:.1}", p.0, p.1));
    }
    d
}

/// Where a label `size` (width, height) goes on a line: the middle of its longest stretch, or
/// another spot along it, the first whose box covers nothing in `taken` and no other line of
/// `others`; None when none is free.
pub fn label_on(pts: &[(f64, f64)], size: (f64, f64), taken: &[Rect], others: &[Vec<(f64, f64)>]) -> Option<(f64, f64)> {
    let mut segs: Vec<usize> = (0..pts.len().saturating_sub(1)).collect();
    let len = |i: usize| (pts[i + 1].0 - pts[i].0).hypot(pts[i + 1].1 - pts[i].1);
    segs.sort_by(|&a, &b| len(b).partial_cmp(&len(a)).unwrap_or(std::cmp::Ordering::Equal));
    // on the line first, then just beside it (above or below, the label's height away)
    let mut ts: Vec<f64> = (1..20).map(|k| k as f64 * 0.05).collect();
    ts.sort_by(|a, b| (a - 0.5).abs().partial_cmp(&(b - 0.5).abs()).unwrap_or(std::cmp::Ordering::Equal));
    for off in [0.0, -1.0, 1.0] {
        for &i in &segs {
            for &t in &ts {
                let p = (pts[i].0 + (pts[i + 1].0 - pts[i].0) * t, pts[i].1 + (pts[i + 1].1 - pts[i].1) * t + off * (size.1 / 2.0 + 4.0));
                let r = (p.0 - size.0 / 2.0 - 3.0, p.1 - size.1 / 2.0 - 2.0, p.0 + size.0 / 2.0 + 3.0, p.1 + size.1 / 2.0 + 2.0);
                if !taken.iter().any(|o| overlap(r, *o)) && !others.iter().any(|l| l.windows(2).any(|w| crosses(w[0], w[1], r))) {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Where a label goes beside a line too short for it (two desks side by side): the nearest spot
/// around the middle of its longest stretch, up to 100 px away, covering nothing in `taken`.
pub fn label_near(pts: &[(f64, f64)], size: (f64, f64), taken: &[Rect], others: &[Vec<(f64, f64)>]) -> Option<(f64, f64)> {
    let len = |i: usize| (pts[i + 1].0 - pts[i].0).hypot(pts[i + 1].1 - pts[i].1);
    let i = (0..pts.len().saturating_sub(1)).max_by(|&a, &b| len(a).partial_cmp(&len(b)).unwrap_or(std::cmp::Ordering::Equal))?;
    let m = ((pts[i].0 + pts[i + 1].0) / 2.0, (pts[i].1 + pts[i + 1].1) / 2.0);
    for k in 1..=20 {
        let d = k as f64 * 5.0;
        for j in 0..16 {
            let a = std::f64::consts::TAU * j as f64 / 16.0;
            let p = (m.0 + d * a.cos(), m.1 + d * a.sin());
            let r = (p.0 - size.0 / 2.0 - 3.0, p.1 - size.1 / 2.0 - 2.0, p.0 + size.0 / 2.0 + 3.0, p.1 + size.1 / 2.0 + 2.0);
            if !taken.iter().any(|o| overlap(r, *o)) && !others.iter().any(|l| l.windows(2).any(|w| crosses(w[0], w[1], r))) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segment_crosses_a_box_only_through_its_inside() {
        let r = (10.0, 10.0, 20.0, 20.0);
        assert!(crosses((0.0, 15.0), (30.0, 15.0), r));
        assert!(!crosses((0.0, 5.0), (30.0, 5.0), r), "above it");
        assert!(!crosses((0.0, 10.0), (30.0, 10.0), r), "along its edge");
        assert!(crosses((15.0, 15.0), (40.0, 40.0), r), "from inside");
        assert!(!crosses((0.0, 0.0), (5.0, 5.0), r), "short of it");
    }

    #[test]
    fn a_route_goes_around_every_box_and_never_through_one() {
        let boxes = [(40.0, -20.0, 60.0, 20.0), (100.0, -50.0, 120.0, 5.0)];
        let router = Router::new(&boxes, 4.0);
        let pts = router.route((0.0, 0.0), (160.0, 0.0));
        assert!(pts.len() > 2, "it turns: {pts:?}");
        assert_eq!((pts[0], *pts.last().unwrap()), ((0.0, 0.0), (160.0, 0.0)));
        for w in pts.windows(2) {
            for b in &boxes {
                assert!(!crosses(w[0], w[1], *b), "{w:?} through {b:?}");
            }
        }
        // nothing in the way: the straight line
        assert_eq!(router.route((0.0, 100.0), (160.0, 100.0)), vec![(0.0, 100.0), (160.0, 100.0)]);
        // a box holding an end is left: the line starts inside it
        let from_inside = router.route((50.0, 0.0), (50.0, 80.0));
        assert_eq!(from_inside, vec![(50.0, 0.0), (50.0, 80.0)]);
    }

    #[test]
    fn a_line_is_cut_at_the_boxes_it_starts_and_ends_in() {
        let pts = vec![(0.0, 0.0), (100.0, 0.0)];
        assert_eq!(leave_start(&pts, (-10.0, -10.0, 10.0, 10.0))[0], (10.0, 0.0));
        assert_eq!(*enter_end(&pts, (90.0, -10.0, 110.0, 10.0)).last().unwrap(), (90.0, 0.0));
    }

    #[test]
    fn a_label_sits_on_its_line_and_covers_nothing_taken() {
        let pts = vec![(0.0, 0.0), (200.0, 0.0), (200.0, 40.0)];
        assert_eq!(label_on(&pts, (40.0, 12.0), &[], &[]), Some((100.0, 0.0)), "the longest stretch's middle");
        let other = vec![(100.0, -50.0), (100.0, 50.0)];
        let q = label_on(&pts, (40.0, 12.0), &[], &[other]).unwrap();
        assert!((q.0 - 100.0).abs() > 23.0, "off the line that crosses it: {q:?}");
        let p = label_on(&pts, (40.0, 12.0), &[(70.0, -10.0, 130.0, 10.0)], &[]).unwrap();
        assert!(p.1.abs() < 1e-9 && !overlap((p.0 - 23.0, -8.0, p.0 + 23.0, 8.0), (70.0, -10.0, 130.0, 10.0)), "{p:?}");
        assert_eq!(label_on(&pts, (40.0, 12.0), &[(-1e4, -1e4, 1e4, 1e4)], &[]), None);
        assert!(rounded(&pts, 8.0).contains(" Q "), "the corner rounded");
    }
}
