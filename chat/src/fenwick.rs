//! Row heights for the virtualised thread: a Fenwick tree, so placing the window, correcting one
//! height and appending a row are each O(log n), never O(session) (the chat design's rule 8).

#[derive(Debug, Default, Clone)]
pub struct Heights {
    raw: Vec<f64>,
    tree: Vec<f64>, // 1-based, tree[0] unused
}

fn low(i: usize) -> usize {
    i & i.wrapping_neg()
}

impl Heights {
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub fn get(&self, i: usize) -> f64 {
        self.raw.get(i).copied().unwrap_or(0.0)
    }

    /// Sum of heights of rows `0..i`.
    pub fn prefix(&self, i: usize) -> f64 {
        let mut i = i.min(self.raw.len());
        let mut s = 0.0;
        while i > 0 {
            s += self.tree[i];
            i -= low(i);
        }
        s
    }

    pub fn total(&self) -> f64 {
        self.prefix(self.raw.len())
    }

    /// Append one row's height.
    pub fn push(&mut self, h: f64) {
        if self.tree.is_empty() {
            self.tree.push(0.0);
        }
        let i = self.raw.len() + 1;
        let v = h + self.prefix(i - 1) - self.prefix(i - low(i));
        self.raw.push(h);
        self.tree.push(v);
    }

    /// Change one row's height.
    pub fn set(&mut self, i: usize, h: f64) {
        let Some(old) = self.raw.get(i).copied() else { return };
        let d = h - old;
        self.raw[i] = h;
        let mut j = i + 1;
        while j < self.tree.len() {
            self.tree[j] += d;
            j += low(j);
        }
    }

    /// Rows put in front: rebuilt whole (once per older page, never per frame).
    pub fn prepend(&mut self, front: &[f64]) {
        let mut all = front.to_vec();
        all.extend_from_slice(&self.raw);
        *self = Self::default();
        for h in all {
            self.push(h);
        }
    }

    /// The row at offset `y` (the last row if `y` is past the end).
    pub fn index_at(&self, y: f64) -> usize {
        let n = self.raw.len();
        if n == 0 {
            return 0;
        }
        let mut pos = 0usize;
        let mut rem = y;
        let mut step = 1usize << (usize::BITS - n.leading_zeros());
        while step > 0 {
            let next = pos + step;
            if next <= n && self.tree[next] <= rem {
                pos = next;
                rem -= self.tree[next];
            }
            step >>= 1;
        }
        pos.min(n - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_and_search() {
        let mut h = Heights::default();
        for x in [10.0, 20.0, 30.0, 40.0, 50.0] {
            h.push(x);
        }
        assert_eq!(h.prefix(3), 60.0);
        assert_eq!(h.total(), 150.0);
        assert_eq!(h.index_at(0.0), 0);
        assert_eq!(h.index_at(29.9), 1);
        assert_eq!(h.index_at(30.0), 2);
        assert_eq!(h.index_at(999.0), 4);
        h.set(1, 25.0);
        assert_eq!(h.prefix(2), 35.0);
        h.prepend(&[5.0, 5.0]);
        assert_eq!(h.len(), 7);
        assert_eq!(h.prefix(3), 20.0);
        assert_eq!(h.total(), 165.0);
    }

    #[test]
    fn large() {
        let mut h = Heights::default();
        for i in 0..5000 {
            h.push((i % 7 + 1) as f64);
        }
        let mut acc = 0.0;
        for i in 0..5000 {
            assert!((h.prefix(i) - acc).abs() < 1e-6);
            acc += (i % 7 + 1) as f64;
        }
        assert_eq!(h.index_at(h.prefix(1234) + 0.5), 1234);
    }
}
