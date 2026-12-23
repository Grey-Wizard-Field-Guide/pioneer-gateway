//! Who did what (turn 33): a chat's rows laid out as a branch graph. The supervisor's rows sit on
//! the main line; each sub-agent branches off where it started, its steps run on its own lane, and
//! it merges back at its result. Sub-agents that overlap in time form one group, drawn by the
//! group's first row, with everyone's rows in that span in the order they happened.
//!
//! Pure: the thread gives it each row's time and kind, and each sub-agent's start, end and rows.
//! Events recorded before the host stamped times make a group of one sub-agent, its steps in order.

use std::collections::{HashMap, HashSet};

/// One parent row, as the layout needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct PRow {
    pub at: Option<f64>,
    /// The sub-agent this row announces (a `Subagent` row).
    pub sub: Option<String>,
    /// The person's own message: a turn starts here and no group crosses it.
    pub user: bool,
}

/// One sub-agent, as the layout needs it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Child {
    pub running: bool,
    /// When it ended, if it has.
    pub end: Option<f64>,
    /// Its rows: id and time.
    pub rows: Vec<(u64, Option<f64>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// A sub-agent starts (its branch leaves the main line); folded, its one line.
    Start(String),
    /// One of a sub-agent's rows.
    Step(String, u64),
    /// A parent row drawn inside the group, at its time.
    Parent(usize),
    /// A sub-agent's result (its branch merges back).
    End(String),
}

/// How a sub-agent's lane is drawn at an item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    /// Leaves the main line here.
    Begin,
    /// Runs past.
    Through,
    /// Merges back here.
    Finish,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub item: Item,
    /// The lanes drawn at this item: (lane index, sub-agent, how).
    pub lanes: Vec<(usize, String, Mark)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Slot {
    Plain,
    /// The first row of a group draws the whole group.
    Head(Vec<Placed>),
    /// Drawn by its group's head.
    Absorbed,
}

/// Lay the rows out. `folded` sub-agents show only their one line: no steps, no lane.
pub fn layout(rows: &[PRow], children: &HashMap<String, Child>, folded: &HashSet<String>) -> Vec<Slot> {
    let n = rows.len();
    let mut slots = vec![Slot::Plain; n];
    let mut i = 0;
    while i < n {
        let Some(c) = rows[i].sub.clone().filter(|c| children.contains_key(c)) else {
            i += 1;
            continue;
        };
        let end_of = |id: &str, start: f64| -> f64 {
            let ch = &children[id];
            if ch.running { f64::INFINITY } else { ch.end.unwrap_or(start) }
        };
        let mut members = vec![(c.clone(), i)];
        let mut parents = Vec::new();
        let mut j = i + 1;
        if let Some(start) = rows[i].at {
            let mut end = end_of(&c, start);
            while j < n {
                let r = &rows[j];
                if r.user {
                    break;
                }
                match (r.at, r.sub.as_ref().filter(|s| children.contains_key(*s))) {
                    (Some(t), Some(s)) if t <= end => {
                        end = end.max(end_of(s, t));
                        members.push((s.clone(), j));
                    }
                    (Some(t), None) if t < end => parents.push(j),
                    _ => break,
                }
                j += 1;
            }
        }
        // The items, with their times; ties keep this order (start, then rows, then the end).
        let mut items: Vec<(f64, u8, usize, Item)> = Vec::new();
        let mut order = 0usize;
        let mut add = |items: &mut Vec<(f64, u8, usize, Item)>, t: f64, rank: u8, it: Item| {
            items.push((t, rank, order, it));
            order += 1;
        };
        for (m, idx) in &members {
            let t0 = rows[*idx].at.unwrap_or(*idx as f64);
            add(&mut items, t0, 0, Item::Start(m.clone()));
            if folded.contains(m) {
                continue;
            }
            let ch = &children[m];
            let mut last = t0;
            for (id, at) in &ch.rows {
                let t = at.unwrap_or(last).max(t0);
                last = t;
                add(&mut items, t, 1, Item::Step(m.clone(), *id));
            }
            if !ch.running {
                let te = ch.end.unwrap_or(last).max(last);
                add(&mut items, te, 2, Item::End(m.clone()));
            }
        }
        for p in &parents {
            add(&mut items, rows[*p].at.unwrap_or(0.0), 1, Item::Parent(*p));
        }
        if rows[i].at.is_some() {
            items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        }
        // Lanes: a sub-agent takes the first free lane at its start and frees it at its end.
        let mut lanes: Vec<Option<String>> = Vec::new();
        let mut placed = Vec::with_capacity(items.len());
        for (_, _, _, it) in items {
            let mut begin = None;
            let mut finish = None;
            match &it {
                Item::Start(m) if !folded.contains(m) => {
                    let k = lanes.iter().position(|l| l.is_none()).unwrap_or_else(|| {
                        lanes.push(None);
                        lanes.len() - 1
                    });
                    lanes[k] = Some(m.clone());
                    begin = Some(m.clone());
                }
                Item::End(m) => finish = Some(m.clone()),
                _ => {}
            }
            let drawn = lanes
                .iter()
                .enumerate()
                .filter_map(|(k, l)| l.clone().map(|m| {
                    let mark = if begin.as_ref() == Some(&m) {
                        Mark::Begin
                    } else if finish.as_ref() == Some(&m) {
                        Mark::Finish
                    } else {
                        Mark::Through
                    };
                    (k, m, mark)
                }))
                .collect();
            if let Some(m) = &finish {
                if let Some(l) = lanes.iter_mut().find(|l| l.as_ref() == Some(m)) {
                    *l = None;
                }
            }
            placed.push(Placed { item: it, lanes: drawn });
        }
        slots[i] = Slot::Head(placed);
        for (_, idx) in members.iter().skip(1) {
            slots[*idx] = Slot::Absorbed;
        }
        for p in parents {
            slots[p] = Slot::Absorbed;
        }
        i = j.max(i + 1);
    }
    slots
}

/// Each turn's rows, (first, last), by the person's messages; the last turn runs to the end.
pub fn turns(rows: &[PRow]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, r) in rows.iter().enumerate() {
        if r.user && i > start {
            out.push((start, i - 1));
            start = i;
        }
    }
    if start < rows.len() {
        out.push((start, rows.len() - 1));
    }
    out
}

/// What a worker did in a turn, in a few words: "1 edit", "read 2 files", "ran the tests".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tally {
    pub edits: usize,
    pub reads: usize,
    pub runs: usize,
    pub searches: usize,
    pub other: usize,
}

impl Tally {
    pub fn calls(&self) -> usize {
        self.edits + self.reads + self.runs + self.searches + self.other
    }

    pub fn words(&self) -> String {
        let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        let mut parts = Vec::new();
        if self.edits > 0 {
            parts.push(plural(self.edits, "edit", "edits"));
        }
        if self.reads > 0 {
            parts.push(format!("read {}", plural(self.reads, "file", "files")));
        }
        if self.runs > 0 {
            parts.push(format!("ran {}", plural(self.runs, "command", "commands")));
        }
        if self.searches > 0 {
            parts.push(plural(self.searches, "search", "searches"));
        }
        if self.other > 0 {
            parts.push(plural(self.other, "other call", "other calls"));
        }
        if parts.is_empty() { "answered".into() } else { parts.join(", ") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(at: Option<f64>) -> PRow {
        PRow { at, sub: None, user: false }
    }
    fn s(at: f64, id: &str) -> PRow {
        PRow { at: Some(at), sub: Some(id.into()), user: false }
    }
    fn u(at: f64) -> PRow {
        PRow { at: Some(at), sub: None, user: true }
    }

    fn kinds(slot: &Slot) -> Vec<String> {
        match slot {
            Slot::Head(items) => items
                .iter()
                .map(|x| match &x.item {
                    Item::Start(m) => format!("S{m}"),
                    Item::Step(m, r) => format!("{m}{r}"),
                    Item::Parent(i) => format!("P{i}"),
                    Item::End(m) => format!("E{m}"),
                })
                .collect(),
            other => vec![format!("{other:?}")],
        }
    }

    #[test]
    fn two_subagents_at_once_interleave_and_merge() {
        // user, "sending both", A starts, B starts, final answer after both end.
        let rows = vec![u(0.0), p(Some(1.0)), s(2.0, "a"), s(3.0, "b"), p(Some(20.0))];
        let mut ch = HashMap::new();
        ch.insert("a".into(), Child { running: false, end: Some(12.0), rows: vec![(1, Some(4.0)), (2, Some(8.0))] });
        ch.insert("b".into(), Child { running: false, end: Some(10.0), rows: vec![(1, Some(6.0))] });
        let slots = layout(&rows, &ch, &HashSet::new());
        assert_eq!(slots[0], Slot::Plain);
        assert_eq!(slots[1], Slot::Plain);
        assert_eq!(kinds(&slots[2]), ["Sa", "Sb", "a1", "b1", "a2", "Eb", "Ea"]);
        assert_eq!(slots[3], Slot::Absorbed);
        assert_eq!(slots[4], Slot::Plain);
        // Two lanes side by side; b merges first and frees its lane.
        let Slot::Head(items) = &slots[2] else { panic!() };
        assert_eq!(items[0].lanes, vec![(0, "a".to_string(), Mark::Begin)]);
        assert_eq!(items[1].lanes, vec![(0, "a".to_string(), Mark::Through), (1, "b".to_string(), Mark::Begin)]);
        assert_eq!(items[5].lanes, vec![(0, "a".to_string(), Mark::Through), (1, "b".to_string(), Mark::Finish)]);
        assert_eq!(items[6].lanes, vec![(0, "a".to_string(), Mark::Finish)]);
    }

    #[test]
    fn a_running_subagent_takes_in_what_comes_while_it_runs() {
        let rows = vec![u(0.0), s(1.0, "a"), p(Some(5.0))];
        let mut ch = HashMap::new();
        ch.insert("a".into(), Child { running: true, end: None, rows: vec![(1, Some(3.0)), (2, Some(7.0))] });
        let slots = layout(&rows, &ch, &HashSet::new());
        assert_eq!(kinds(&slots[1]), ["Sa", "a1", "P2", "a2"]);
        assert_eq!(slots[2], Slot::Absorbed);
    }

    #[test]
    fn folded_is_one_line_and_old_chats_keep_their_order() {
        let rows = vec![u(0.0), s(1.0, "a"), p(Some(9.0))];
        let mut ch = HashMap::new();
        ch.insert("a".into(), Child { running: false, end: Some(5.0), rows: vec![(1, Some(3.0))] });
        let folded: HashSet<String> = ["a".to_string()].into();
        let slots = layout(&rows, &ch, &folded);
        assert_eq!(kinds(&slots[1]), ["Sa"]);
        let Slot::Head(items) = &slots[1] else { panic!() };
        assert!(items[0].lanes.is_empty());
        // No times (recorded before the host stamped them): a group of one, steps in order.
        let old = vec![PRow { at: None, sub: None, user: true }, PRow { at: None, sub: Some("a".into()), user: false }, p(None)];
        let mut ch = HashMap::new();
        ch.insert("a".into(), Child { running: false, end: Some(0.0), rows: vec![(1, None), (2, None)] });
        let slots = layout(&old, &ch, &HashSet::new());
        assert_eq!(kinds(&slots[1]), ["Sa", "a1", "a2", "Ea"]);
        assert_eq!(slots[2], Slot::Plain);
    }

    #[test]
    fn a_new_message_ends_a_group_and_turns_split_there() {
        let rows = vec![u(0.0), s(1.0, "a"), u(2.0), p(Some(3.0))];
        let mut ch = HashMap::new();
        ch.insert("a".into(), Child { running: true, end: None, rows: vec![] });
        let slots = layout(&rows, &ch, &HashSet::new());
        assert_eq!(slots[2], Slot::Plain);
        assert_eq!(slots[3], Slot::Plain);
        assert_eq!(turns(&rows), vec![(0, 1), (2, 3)]);
    }

    #[test]
    fn a_tally_reads_as_words() {
        assert_eq!(Tally { edits: 1, ..Default::default() }.words(), "1 edit");
        assert_eq!(Tally { reads: 2, runs: 1, ..Default::default() }.words(), "read 2 files, ran 1 command");
        assert_eq!(Tally::default().words(), "answered");
    }
}
