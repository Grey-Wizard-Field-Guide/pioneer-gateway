//! Layered left-to-right layout: longest-path layers, groups as horizontal lanes, a few
//! barycenter sweeps inside each (layer, lane) cell to cut crossings.

use std::collections::HashMap;

pub struct LNode {
    pub group: Option<String>,
    pub w: f64,
    pub h: f64,
    /// In a box that sits beside what holds it: under it, in its own column (the left of its
    /// line), rather than out to the right with what it runs.
    pub beside: bool,
    /// Lays the boxes it holds side by side, left to right, tops level, instead of each under
    /// the one before.
    pub boxes_across: bool,
}

pub const COL_GAP: f64 = 150.0;
pub const ROW_GAP: f64 = 44.0;
pub const LANE_GAP: f64 = 84.0;

/// Top-left positions, one per node, in input order. `edges` are (from, to) indices.
pub fn layout(nodes: &[LNode], edges: &[(usize, usize)]) -> Vec<(f64, f64)> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let fwd = forward_edges(n, edges);

    // Longest path from the sources.
    let mut indeg = vec![0usize; n];
    let mut succ = vec![Vec::new(); n];
    let mut pred = vec![Vec::new(); n];
    for &(a, b) in &fwd {
        indeg[b] += 1;
        succ[a].push(b);
        pred[b].push(a);
    }
    let mut layer = vec![0usize; n];
    let mut queue: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut head = 0;
    while head < queue.len() {
        let v = queue[head];
        head += 1;
        for &w in &succ[v] {
            layer[w] = layer[w].max(layer[v] + 1);
            indeg[w] -= 1;
            if indeg[w] == 0 {
                queue.push(w);
            }
        }
    }
    let layers = layer.iter().max().copied().unwrap_or(0) + 1;

    // Lanes in order of first appearance; ungrouped nodes share one lane.
    let mut lanes: Vec<Option<String>> = Vec::new();
    for node in nodes {
        if !lanes.contains(&node.group) {
            lanes.push(node.group.clone());
        }
    }
    let lane_of: Vec<usize> = nodes
        .iter()
        .map(|nd| lanes.iter().position(|l| *l == nd.group).unwrap())
        .collect();

    // cells[layer][lane] = node indices in order.
    let mut cells = vec![vec![Vec::<usize>::new(); lanes.len()]; layers];
    for v in 0..n {
        cells[layer[v]][lane_of[v]].push(v);
    }

    // Barycenter sweeps. Rank = position in the column (lanes concatenated).
    let rank_of = |cells: &Vec<Vec<Vec<usize>>>| {
        let mut rank = vec![0.0f64; n];
        for col in cells {
            let mut r = 0.0;
            for cell in col {
                for &v in cell {
                    rank[v] = r;
                    r += 1.0;
                }
            }
        }
        rank
    };
    for sweep in 0..8 {
        let down = sweep % 2 == 0;
        let rank = rank_of(&cells);
        let order: Vec<usize> = if down {
            (0..layers).collect()
        } else {
            (0..layers).rev().collect()
        };
        for l in order {
            for cell in cells[l].iter_mut() {
                let mut keyed: Vec<(f64, usize)> = cell
                    .iter()
                    .map(|&v| {
                        let nbrs = if down { &pred[v] } else { &succ[v] };
                        let key = if nbrs.is_empty() {
                            rank[v]
                        } else {
                            nbrs.iter().map(|&u| rank[u]).sum::<f64>() / nbrs.len() as f64
                        };
                        (key, v)
                    })
                    .collect();
                keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                *cell = keyed.into_iter().map(|(_, v)| v).collect();
            }
        }
    }

    // Columns: as wide as their widest node.
    let mut col_w = vec![0.0f64; layers];
    for v in 0..n {
        col_w[layer[v]] = col_w[layer[v]].max(nodes[v].w);
    }
    let mut col_x = vec![0.0f64; layers];
    for l in 1..layers {
        col_x[l] = col_x[l - 1] + col_w[l - 1] + COL_GAP;
    }
    let row_h = nodes.iter().map(|nd| nd.h).fold(0.0, f64::max) + ROW_GAP;

    let mut pos = vec![(0.0, 0.0); n];
    let mut lane_top = 0.0;
    for lane in 0..lanes.len() {
        let rows = (0..layers).map(|l| cells[l][lane].len()).max().unwrap_or(0);
        for l in 0..layers {
            let cell = &cells[l][lane];
            let offset = (rows - cell.len()) as f64 * row_h / 2.0;
            for (i, &v) in cell.iter().enumerate() {
                pos[v] = (
                    col_x[l] + (col_w[l] - nodes[v].w) / 2.0,
                    lane_top + offset + i as f64 * row_h,
                );
            }
        }
        lane_top += rows as f64 * row_h - ROW_GAP + LANE_GAP;
    }
    pos
}

/// The edges with cycles broken: a depth-first walk in input order drops every edge back
/// to a node still on the stack. Self loops go too.
fn forward_edges(n: usize, edges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(a, b) in edges {
        out.entry(a).or_default().push(b);
    }
    // 0 = unseen, 1 = on stack, 2 = done
    let mut state = vec![0u8; n];
    let mut keep = Vec::new();
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        state[root] = 1;
        while let Some(&mut (v, ref mut i)) = stack.last_mut() {
            let next = out.get(&v).and_then(|o| o.get(*i)).copied();
            match next {
                Some(w) => {
                    *i += 1;
                    match state[w] {
                        0 => {
                            keep.push((v, w));
                            state[w] = 1;
                            stack.push((w, 0));
                        }
                        2 => keep.push((v, w)),
                        _ => {} // back edge or self loop
                    }
                }
                None => {
                    state[v] = 2;
                    stack.pop();
                }
            }
        }
    }
    keep
}

/// Outline layout: a sequence reads top to bottom, what each step runs reads to its right.
///
/// An edge whose kind is `then` puts its target in the same column, below everything its
/// source's row subtree used. Any other edge puts its target one column to the right, on the
/// next free row from its source's row. Each node is placed once, at its first visit;
/// later edges into it (like a loop's "next turn") do not move it.
pub fn outline(nodes: &[LNode], edges: &[(usize, usize, bool)], across: &[bool]) -> Vec<(f64, f64)> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let groups: Vec<Option<String>> = nodes.iter().map(|nd| nd.group.clone()).collect();
    let cell = outline_cells(n, edges, &groups, across);
    let row_h = nodes.iter().map(|nd| nd.h).fold(0.0, f64::max) + OUTLINE_ROW_GAP;

    // Groups sit side by side, top-aligned, in the order they start; inside each, the outline
    // runs down. Ungrouped nodes form one group of their own.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&v| (cell[v].1, v));
    let mut groups: Vec<Option<String>> = Vec::new();
    for &v in &order {
        if !groups.contains(&nodes[v].group) {
            groups.push(nodes[v].group.clone());
        }
    }
    let mut pos = vec![(0.0, 0.0); n];
    let mut placed = vec![false; n];
    let mut group_top: Vec<(Option<String>, f64)> = Vec::new();
    let mut x_off = 0.0;
    for g in &groups {
        let members: Vec<usize> = (0..n).filter(|&v| &nodes[v].group == g).collect();
        // Level with what leads into it: a sequence continues from the top of the group it
        // came from; something a node runs starts on that node's row.
        let top = edges
            .iter()
            .find(|&&(a, b, _)| placed[a] && &nodes[a].group != g && &nodes[b].group == g)
            .map(|&(a, _, then)| {
                if then {
                    group_top
                        .iter()
                        .find(|(name, _)| name == &nodes[a].group)
                        .map(|(_, y)| *y)
                        .unwrap_or(pos[a].1)
                } else {
                    pos[a].1
                }
            })
            .unwrap_or(0.0);
        group_top.push((g.clone(), top));
        let min_row = members.iter().map(|&v| cell[v].1).min().unwrap_or(0);
        let min_col = members.iter().map(|&v| cell[v].0).min().unwrap_or(0);
        let cols = members.iter().map(|&v| cell[v].0 - min_col).max().unwrap_or(0) + 1;
        let mut col_w = vec![0.0f64; cols];
        for &v in &members {
            let c = cell[v].0 - min_col;
            col_w[c] = col_w[c].max(nodes[v].w);
        }
        let mut col_x = vec![0.0f64; cols];
        for c in 1..cols {
            col_x[c] = col_x[c - 1] + col_w[c - 1] + OUTLINE_COL_GAP;
        }
        for &v in &members {
            let c = cell[v].0 - min_col;
            pos[v] = (
                x_off + col_x[c] + (col_w[c] - nodes[v].w) / 2.0,
                top + (cell[v].1 - min_row) as f64 * row_h,
            );
            placed[v] = true;
        }
        x_off += col_x[cols - 1] + col_w[cols - 1] + OUTLINE_GROUP_GAP;
    }
    pos
}

/// Outline layout with the groups in place: one tree, each group's box drawn around its nodes
/// where they stand.
///
/// - What a node runs goes one column to the right, starting on the node's own row: first the
///   children in its own box (stacked), then each other box its children are in, one under
///   the other, in the order they come, then its children in no box.
/// - A box reserves rows only for its own members: what comes after a node in its sequence
///   (`then`) goes straight under that node's own-box block, not under the boxes to its right.
///   Across (a group laid out left to right), it goes on the same row, right of the block; the
///   members of an across box sit side by side; and what a node in it holds (its own-box
///   children, and its other boxes) goes under it instead of beside it.
/// - A box placed to the right of a node lines up with that node's row, unless something is
///   already there in that column or beyond: then it starts under that, one box gap down.
/// - One row pitch inside boxes, one gap between boxes; boxes keep room for their label strip
///   above and their padding below. Columns are left aligned.
pub fn outline_in_place(nodes: &[LNode], edges: &[(usize, usize, bool)], across: &[bool], root_rows: &[Vec<usize>], root_stacks: &[Vec<usize>]) -> Vec<(f64, f64)> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let (col, y) = in_place(nodes, edges, across, root_rows, root_stacks);
    let cols = col.iter().copied().max().unwrap_or(0) + 1;
    let mut col_w = vec![0.0f64; cols];
    for v in 0..n {
        col_w[col[v]] = col_w[col[v]].max(nodes[v].w);
    }
    let mut col_x = vec![0.0f64; cols];
    for c in 1..cols {
        col_x[c] = col_x[c - 1] + col_w[c - 1] + OUTLINE_COL_GAP;
    }
    (0..n).map(|v| (col_x[col[v]], y[v])).collect()
}

/// The column and top of every node in the in-place outline (see [`outline_in_place`]).
///
/// `root_rows`: roots placed in rows, each row under the one before, the roots in a row side by
/// side (each with everything under it), tops level; roots in no row come after, each under
/// the one before.
///
/// `root_stacks`: roots in stacks, each stack's roots one under the next (an engine: its systems
/// above its world); the stacks side by side, never sharing a column; the roots at the same depth
/// in every stack level with each other.
pub fn in_place(nodes: &[LNode], edges: &[(usize, usize, bool)], across: &[bool], root_rows: &[Vec<usize>], root_stacks: &[Vec<usize>]) -> (Vec<usize>, Vec<f64>) {
    let n = nodes.len();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut next: Vec<Option<usize>> = vec![None; n];
    let mut indeg = vec![0usize; n];
    for &(a, b, then) in edges {
        if a == b {
            continue;
        }
        if then {
            if next[a].is_none() {
                next[a] = Some(b);
            }
        } else {
            kids[a].push(b);
        }
        indeg[b] += 1;
    }
    struct L<'a> {
        nodes: &'a [LNode],
        kids: Vec<Vec<usize>>,
        next: Vec<Option<usize>>,
        across: &'a [bool],
        col: Vec<usize>,
        y: Vec<f64>,
        done: Vec<bool>,
        /// the lowest point used in each column so far, box padding included
        bottom: Vec<f64>,
    }
    impl L<'_> {
        fn mark(&mut self, c: usize, b: f64) {
            if self.bottom.len() <= c {
                self.bottom.resize(c + 1, f64::NEG_INFINITY);
            }
            self.bottom[c] = self.bottom[c].max(b);
        }
        fn clear_from(&self, c: usize) -> f64 {
            self.bottom.iter().skip(c).copied().fold(f64::NEG_INFINITY, f64::max)
        }
        fn same(&self, a: usize, b: usize) -> bool {
            self.nodes[a].group.is_some() && self.nodes[a].group == self.nodes[b].group
        }
        /// Places `v` at (col, y) and everything under it; returns the bottom of its own-box
        /// block and the last column it used.
        fn place(&mut self, v: usize, col: usize, y: f64) -> (f64, usize) {
            self.done[v] = true;
            self.col[v] = col;
            self.y[v] = y;
            let h = self.nodes[v].h;
            self.mark(col, y + h);
            let mut own = y + h;
            let mut right = col;
            let kids = self.kids[v].clone();
            // its own box's children: stacked to the right; across, stacked under it, so the
            // sequence running along the row passes nothing
            let sideways = self.across.get(v).copied().unwrap_or(false);
            let mut cy = if sideways { y + h + IN_PLACE_ROW_GAP } else { y };
            let own_kids: Vec<usize> = kids.iter().copied().filter(|&c| self.same(v, c)).collect();
            for c in own_kids {
                if self.done[c] {
                    continue;
                }
                let (b, r) = self.place(c, if sideways { col } else { col + 1 }, cy);
                own = own.max(b);
                right = right.max(r);
                cy = b + IN_PLACE_ROW_GAP;
            }
            // the other boxes and the children in no box: one column to the right, each
            // region under the one before, the first level with this node where there is room
            let mut regions: Vec<(Option<String>, Vec<usize>)> = Vec::new();
            let other_kids: Vec<usize> = kids.iter().copied().filter(|&c| !self.done[c] && !self.same(v, c)).collect();
            for c in other_kids {
                match &self.nodes[c].group {
                    Some(g) => match regions.iter_mut().find(|(k, _)| k.as_ref() == Some(g)) {
                        Some((_, m)) => m.push(c),
                        None => regions.push((Some(g.clone()), vec![c])),
                    },
                    None => regions.push((None, vec![c])),
                }
            }
            // boxes beside it: under it, in its own column, one under the next
            let (side, regions): (Vec<_>, Vec<_>) = regions.into_iter().partition(|(g, m)| g.is_some() && m.first().is_some_and(|&c| self.nodes[c].beside));
            let mut sy = y + h + BOX_GAP + BOX_TOP;
            for (_, members) in side {
                let mut last = sy;
                let mut my = sy;
                for c in members {
                    if self.done[c] {
                        continue;
                    }
                    let (b, _) = self.place(c, col, my);
                    last = last.max(b);
                    my = b + IN_PLACE_ROW_GAP;
                }
                self.mark(col, last + BOX_PAD);
                own = own.max(last + BOX_PAD);
                sy = last + BOX_PAD + BOX_GAP + BOX_TOP;
            }
            // what it holds in other boxes: to its right, or, across, under it; in the order
            // it holds them
            let rcol = if sideways { col } else { col + 1 };
            let boxes_across = self.nodes[v].boxes_across;
            let mut next_box_col = rcol;
            for (g, members) in regions {
                let inset = if g.is_some() { BOX_TOP } else { 0.0 };
                let rcol = if boxes_across { next_box_col } else { rcol };
                let clear = self.clear_from(rcol);
                let base = if sideways { own + BOX_PAD + BOX_GAP + inset } else { y };
                let start = if boxes_across { y + inset } else if clear.is_finite() { base.max(clear + BOX_GAP + inset) } else { base };
                // a box laid out across puts its members side by side
                let row = members.first().is_some_and(|&c| self.across.get(c).copied().unwrap_or(false));
                let (mut mc, mut my) = (rcol, start);
                let mut last = start;
                let mut rc = rcol;
                for c in members {
                    if self.done[c] {
                        continue;
                    }
                    let (b, r) = self.place(c, mc, my);
                    last = last.max(b);
                    rc = rc.max(r);
                    if row {
                        mc = r + 1;
                    } else {
                        my = b + IN_PLACE_ROW_GAP;
                    }
                }
                if g.is_some() {
                    // the box's padding below, in every column the box spans
                    for c in rcol..=rc {
                        self.mark(c, last + BOX_PAD);
                    }
                }
                if sideways || boxes_across {
                    own = own.max(last + if g.is_some() { BOX_PAD } else { 0.0 });
                }
                right = right.max(rc);
                next_box_col = rc + 1;
            }
            // what comes after it in its sequence
            if let Some(w) = self.next[v].filter(|&w| !self.done[w]) {
                if self.across.get(v).copied().unwrap_or(false) && self.across.get(w).copied().unwrap_or(false) {
                    let (b, r) = self.place(w, right + 1, y);
                    own = own.max(b);
                    right = right.max(r);
                } else {
                    let (b, r) = self.place(w, col, own + IN_PLACE_ROW_GAP);
                    own = own.max(b);
                    right = right.max(r);
                }
            }
            (own, right)
        }
    }
    let mut l = L { nodes, kids, next, across, col: vec![0; n], y: vec![0.0; n], done: vec![false; n], bottom: Vec::new() };
    let roots: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    // stacks: each in its own columns, its roots one under the next; then each depth levelled
    if !root_stacks.is_empty() {
        let mut next_col = 0;
        let mut placed: Vec<Vec<Vec<usize>>> = Vec::new(); // per stack, per depth: the nodes it placed
        for stack in root_stacks {
            let start = next_col;
            let mut right = start;
            let mut per_depth = Vec::new();
            for (k, &v) in stack.iter().enumerate() {
                if v >= n || l.done[v] { per_depth.push(Vec::new()); continue; }
                let before: Vec<bool> = l.done.clone();
                let top = l.clear_from(start);
                let y = if k == 0 || !top.is_finite() { 0.0 } else { top + BOX_GAP + BOX_TOP + WORLD_GAP };
                let (_, r) = l.place(v, start, y);
                right = right.max(r);
                per_depth.push((0..n).filter(|&i| l.done[i] && !before[i]).collect());
            }
            placed.push(per_depth);
            next_col = right + 2;
        }
        // level each depth: move every stack's root at that depth down to the lowest of them
        let depths = placed.iter().map(|p| p.len()).max().unwrap_or(0);
        for dth in 1..depths {
            let tops: Vec<Option<f64>> = placed.iter().map(|p| p.get(dth).and_then(|ns| ns.iter().map(|&i| l.y[i]).reduce(f64::min))).collect();
            let target = tops.iter().flatten().copied().fold(f64::NEG_INFINITY, f64::max);
            for (si, t) in tops.iter().enumerate() {
                let Some(t) = t else { continue };
                let dy = target - t;
                if dy <= 0.0 { continue; }
                for later in dth..placed[si].len() {
                    for &i in &placed[si][later] { l.y[i] += dy; }
                }
            }
        }
    }
    for row in root_rows {
        let top = l.clear_from(0);
        // rows of roots are worlds: room between rows for their boxes
        let y = if top.is_finite() { top + BOX_GAP + BOX_TOP + WORLD_GAP } else { 0.0 };
        let mut next_col = 0;
        for &v in row {
            if v < n && !l.done[v] {
                let (_, right) = l.place(v, next_col, y);
                // an empty column between roots side by side: room for the boxes drawn round them
                next_col = right + 2;
            }
        }
    }
    for v in roots.into_iter().chain(0..n) {
        if !l.done[v] {
            let top = l.clear_from(0);
            let y = if top.is_finite() { top + BOX_GAP + BOX_TOP } else { 0.0 };
            l.place(v, 0, y);
        }
    }
    (l.col, l.y)
}

/// In place: the row pitch's gap, the gap between boxes, a box's room above its first node
/// (its label strip and padding) and below its last (padding). Kept in step with the boxes
/// the page draws (`Groups` in main.rs: 14 around, 30 above).
pub const IN_PLACE_ROW_GAP: f64 = 18.0;
pub const BOX_GAP: f64 = 22.0;
pub const BOX_TOP: f64 = 30.0;
pub const BOX_PAD: f64 = 14.0;
/// Extra room between rows of roots, for the world boxes drawn around them (see `Groups`).
pub const WORLD_GAP: f64 = 110.0;

pub const OUTLINE_ROW_GAP: f64 = 30.0;
pub const OUTLINE_COL_GAP: f64 = 90.0;
pub const OUTLINE_GROUP_GAP: f64 = 90.0;

/// The (column, row) of every node in the outline, in input order.
///
/// Something a node runs that sits in another group is laid out in that group's own box, so it
/// takes no rows from the column it hangs off.
///
/// A sequence between two nodes that are both `across` runs left to right: what comes after a
/// node goes on its row, to the right of everything its block used.
pub fn outline_cells(n: usize, edges: &[(usize, usize, bool)], groups: &[Option<String>], across: &[bool]) -> Vec<(usize, usize)> {
    let mut out: Vec<Vec<(usize, bool)>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for &(a, b, then) in edges {
        if a != b {
            out[a].push((b, then));
            indeg[b] += 1;
        }
    }
    let mut cell: Vec<Option<(usize, usize)>> = vec![None; n];
    let mut next_row = 0usize;

    // Places `v` at (col, row) and everything reachable from it; returns the last row and the
    // last column used.
    fn place(
        v: usize,
        col: usize,
        row: usize,
        out: &[Vec<(usize, bool)>],
        groups: &[Option<String>],
        across: &[bool],
        cell: &mut [Option<(usize, usize)>],
    ) -> (usize, usize) {
        cell[v] = Some((col, row));
        let mut last = row;
        let mut right = col;
        // What it runs: to the right, starting on its own row.
        let mut r = row;
        for &(w, then) in &out[v] {
            if !then && cell[w].is_none() {
                let (end, rc) = place(w, col + 1, r, out, groups, across, cell);
                if groups[w] == groups[v] {
                    last = last.max(end);
                    right = right.max(rc);
                    r = last + 1;
                }
            }
        }
        // What comes after it: same column, below its whole block; or, across, same row, to
        // the right of its whole block.
        for &(w, then) in &out[v] {
            if then && cell[w].is_none() {
                let side = across.get(v).copied().unwrap_or(false) && across.get(w).copied().unwrap_or(false);
                let (end, rc) = if side {
                    place(w, right + 1, row, out, groups, across, cell)
                } else {
                    place(w, col, last + 1, out, groups, across, cell)
                };
                if groups[w] == groups[v] {
                    last = last.max(end);
                    right = right.max(rc);
                }
            }
        }
        (last, right)
    }

    let roots: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    for v in roots.into_iter().chain(0..n) {
        if cell[v].is_none() {
            next_row = place(v, 0, next_row, &out, groups, across, &mut cell).0 + 1;
        }
    }
    cell.into_iter().map(|c| c.unwrap_or((0, 0))).collect()
}
