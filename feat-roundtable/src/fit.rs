//! How the room fits the viewpoint: the one thing the page works out itself. Plus the plain
//! geometry of drawing what the document places (points on the ring, labels packed along a wall).

use crate::doc::RoomSize;

/// The margin kept around the room, in pixels.
pub const MARGIN: f64 = 14.0;

/// The scale (pixels per metre) and offset that fit the room in the viewpoint, and back.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fit {
    pub scale: f64,
    pub ox: f64,
    pub oy: f64,
}

impl Fit {
    /// A place in the room (metres) to a point in the viewpoint (pixels).
    pub fn to_screen(&self, x: f64, z: f64) -> (f64, f64) {
        (self.ox + x * self.scale, self.oy + z * self.scale)
    }

    /// A point in the viewpoint (pixels) to a place in the room (metres).
    pub fn to_room(&self, px: f64, py: f64) -> (f64, f64) {
        ((px - self.ox) / self.scale, (py - self.oy) / self.scale)
    }
}

/// The scale and offset that fit the whole room, north at the top, in `width` × `height` pixels,
/// centred, with [`MARGIN`] around it.
pub fn fit(room: &RoomSize, width: f64, height: f64) -> Fit {
    let (w, d) = (room.width.max(0.1) as f64, room.depth.max(0.1) as f64);
    let scale = ((width - 2.0 * MARGIN) / w).min((height - 2.0 * MARGIN) / d).max(1.0);
    Fit { scale, ox: (width - w * scale) / 2.0, oy: (height - d * scale) / 2.0 }
}

/// As [`fit`], but so that every desk's box (drawn `hw` × `hh` pixels each side of its place, at a
/// fixed size whatever the scale) also stays inside the viewpoint: the scale shrinks until the room
/// and every box fit, and the whole is centred.
pub fn fit_with(room: &RoomSize, desks: &[(f32, f32)], hw: f64, hh: f64, width: f64, height: f64) -> Fit {
    let mut f = fit(room, width, height);
    let (w, d) = (room.width.max(0.1) as f64, room.depth.max(0.1) as f64);
    for _ in 0..80 {
        let s = f.scale;
        let left = desks.iter().map(|&(x, _)| x as f64 * s - hw).fold(0.0, f64::min);
        let right = desks.iter().map(|&(x, _)| x as f64 * s + hw).fold(w * s, f64::max);
        let top = desks.iter().map(|&(_, z)| z as f64 * s - hh).fold(0.0, f64::min);
        let bottom = desks.iter().map(|&(_, z)| z as f64 * s + hh).fold(d * s, f64::max);
        let (room_w, room_h) = (width - 2.0 * MARGIN, height - 2.0 * MARGIN);
        if (right - left <= room_w && bottom - top <= room_h) || s <= 1.0 {
            return Fit { scale: s, ox: MARGIN + (room_w - (right - left)) / 2.0 - left, oy: MARGIN + (room_h - (bottom - top)) / 2.0 - top };
        }
        f.scale = (s * 0.97).max(1.0);
    }
    f
}

/// A point on an ellipse at `deg` degrees clockwise from north (screen: y grows down).
pub fn on_ellipse(cx: f64, cy: f64, rx: f64, ry: f64, deg: f64) -> (f64, f64) {
    let t = deg.to_radians();
    (cx + rx * t.sin(), cy - ry * t.cos())
}

/// The angle, degrees clockwise from north in 0..360, of a point seen from the middle.
pub fn angle_of(cx: f64, cy: f64, x: f64, y: f64) -> f64 {
    let a = (x - cx).atan2(cy - y).to_degrees();
    if a < 0.0 { a + 360.0 } else { a }
}

/// How far clockwise an arc runs from `from` to `to`, in degrees (0 < span ≤ 360).
pub fn span(from: f64, to: f64) -> f64 {
    let s = (to - from).rem_euclid(360.0);
    if s == 0.0 { 360.0 } else { s }
}

/// An SVG path along an ellipse, clockwise from `from` for `sweep` degrees.
pub fn arc_path(cx: f64, cy: f64, rx: f64, ry: f64, from: f64, sweep: f64) -> String {
    let (x0, y0) = on_ellipse(cx, cy, rx, ry, from);
    let sweep = sweep.min(359.9);
    let (x1, y1) = on_ellipse(cx, cy, rx, ry, from + sweep);
    let large = if sweep > 180.0 { 1 } else { 0 };
    format!("M {x0:.1} {y0:.1} A {rx:.1} {ry:.1} 0 {large} 1 {x1:.1} {y1:.1}")
}

/// A path for a label written along an ellipse, centred at `mid` and `half` degrees each way,
/// running so the text reads left to right (counter-clockwise across the south half).
pub fn label_path(cx: f64, cy: f64, rx: f64, ry: f64, mid: f64, half: f64) -> String {
    let m = mid.rem_euclid(360.0);
    let south = m > 90.0 && m < 270.0;
    let (a, b) = if south { (mid + half, mid - half) } else { (mid - half, mid + half) };
    let (x0, y0) = on_ellipse(cx, cy, rx, ry, a);
    let (x1, y1) = on_ellipse(cx, cy, rx, ry, b);
    let large = if 2.0 * half > 180.0 { 1 } else { 0 };
    let sweep = if south { 0 } else { 1 };
    format!("M {x0:.1} {y0:.1} A {rx:.1} {ry:.1} 0 {large} {sweep} {x1:.1} {y1:.1}")
}

/// Labels packed along a wall: each wants to sit centred at `want` (pixels along the wall; None:
/// at the end of the wall) and is `width` wide. Returns each label's (left edge, row), in the
/// input's order. Labels keep the order of what they want; a label that does not fit in a row
/// goes to the next, up to `rows`; the last row takes what is left.
pub fn pack_wall(items: &[(Option<f64>, f64)], left: f64, right: f64, gap: f64, rows: usize) -> Vec<(f64, usize)> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let ka = items[a].0.unwrap_or(f64::INFINITY);
        let kb = items[b].0.unwrap_or(f64::INFINITY);
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(&b))
    });
    // those beside no desk stand together at the end of the wall
    let tail: f64 = items.iter().filter(|i| i.0.is_none()).map(|i| i.1 + gap).sum::<f64>() - gap;
    let mut tail_at = right - tail.max(0.0);
    let rows = rows.max(1);
    let mut cursor = vec![left; rows];
    let mut out = vec![(left, 0usize); items.len()];
    for i in order {
        let (want, w) = items[i];
        let target = match want {
            Some(c) => c - w / 2.0,
            None => {
                let t = tail_at;
                tail_at += w + gap;
                t
            }
        };
        let mut placed = None;
        for (r, c) in cursor.iter().enumerate() {
            let x = target.max(*c).min(right - w).max(*c);
            if x + w <= right + 0.5 {
                placed = Some((x, r));
                break;
            }
        }
        let (x, r) = placed.unwrap_or((cursor[rows - 1], rows - 1));
        cursor[r] = x + w + gap;
        out[i] = (x, r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_centres_and_round_trips() {
        let room = RoomSize { width: 10.0, depth: 5.0 };
        let f = fit(&room, 1000.0 + 2.0 * MARGIN, 1000.0);
        assert!((f.scale - 100.0).abs() < 1e-9, "the width decides: {f:?}");
        let (px, py) = f.to_screen(10.0, 5.0);
        assert!((px - (1000.0 + MARGIN)).abs() < 1e-9);
        assert!((py - (500.0 + (1000.0 - 500.0) / 2.0)).abs() < 1e-9);
        let (x, z) = f.to_room(px, py);
        assert!((x - 10.0).abs() < 1e-9 && (z - 5.0).abs() < 1e-9);
        let tall = fit(&room, 2000.0, 300.0 + 2.0 * MARGIN);
        assert!((tall.scale - 60.0).abs() < 1e-9, "the depth decides: {tall:?}");
    }

    #[test]
    fn fit_with_keeps_every_desk_box_inside() {
        let room = RoomSize { width: 10.0, depth: 10.0 };
        let plain = fit(&room, 1000.0 + 2.0 * MARGIN, 1000.0 + 2.0 * MARGIN);
        // a desk on the west wall: its box would stick out by its half width
        let f = fit_with(&room, &[(0.0, 5.0)], 100.0, 40.0, 1000.0 + 2.0 * MARGIN, 1000.0 + 2.0 * MARGIN);
        assert!(f.scale < plain.scale, "shrunk: {f:?}");
        let (x, _) = f.to_screen(0.0, 5.0);
        assert!(x - 100.0 >= MARGIN - 1e-6, "the box's left edge is inside: {x}");
        let (rx, _) = f.to_screen(10.0, 0.0);
        assert!(rx <= 1000.0 + MARGIN + 1e-6, "the room's east wall is inside: {rx}");
        // desks well inside: the same as fit
        assert_eq!(fit_with(&room, &[(5.0, 5.0)], 100.0, 40.0, 1000.0 + 2.0 * MARGIN, 1000.0 + 2.0 * MARGIN), plain);
    }

    #[test]
    fn angles_clockwise_from_north() {
        let (x, y) = on_ellipse(0.0, 0.0, 2.0, 1.0, 90.0);
        assert!((x - 2.0).abs() < 1e-9 && y.abs() < 1e-9, "east");
        let (x, y) = on_ellipse(0.0, 0.0, 2.0, 1.0, 180.0);
        assert!(x.abs() < 1e-9 && (y - 1.0).abs() < 1e-9, "south is down");
        assert!((angle_of(0.0, 0.0, -1.0, 0.0) - 270.0).abs() < 1e-9);
        assert!((span(332.0, 249.0) - 277.0).abs() < 1e-9);
        assert!((span(10.0, 10.0) - 360.0).abs() < 1e-9);
    }

    #[test]
    fn walls_pack_in_order_without_overlap() {
        let items = [(Some(100.0), 60.0), (Some(110.0), 60.0), (None, 40.0), (Some(500.0), 60.0)];
        // several beside no desk: together at the end, in one row when they fit
        let ends = pack_wall(&[(None, 40.0), (None, 40.0), (None, 40.0)], 0.0, 600.0, 6.0, 2);
        assert_eq!(ends, vec![(428.0, 0), (474.0, 0), (520.0, 0)].into_iter().map(|(x, r)| (x + 40.0, r)).collect::<Vec<_>>());
        let out = pack_wall(&items, 0.0, 600.0, 6.0, 2);
        assert_eq!(out[0], (70.0, 0));
        assert_eq!(out[1], (136.0, 0), "pushed right, not on top");
        assert_eq!(out[3], (470.0, 0));
        assert_eq!(out[2], (560.0, 0), "no one beside it: the end of the wall");
        // too many for one row: the rest go to the next
        let many = vec![(Some(50.0), 200.0); 4];
        let out = pack_wall(&many, 0.0, 450.0, 6.0, 2);
        assert_eq!(out.iter().filter(|(_, r)| *r == 1).count(), 2);
    }
}
